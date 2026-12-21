//! membridge = yearbridge (eos-bench/year2026/rust-bridge, ein Prozess für viele Pläne) +
//! Speicherzähler (`--features count`: lebende Heap-Bytes vor/nach jedem Plan, Spitze im Plan)
//! bzw. Allokator-Wahl (`--features mimalloc`). Antwortzeile wie yearbridge, plus `mem`/`cache_keys`.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "count")]
mod count {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    pub static LIVE: AtomicUsize = AtomicUsize::new(0);
    pub static PEAK: AtomicUsize = AtomicUsize::new(0);
    pub static N: AtomicUsize = AtomicUsize::new(0);
    pub struct Counting;
    fn add(n: usize) {
        let l = LIVE.fetch_add(n, Relaxed) + n;
        PEAK.fetch_max(l, Relaxed);
        N.fetch_add(1, Relaxed);
    }
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            let p = unsafe { System.alloc(l) };
            if !p.is_null() { add(l.size()); }
            p
        }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            let p = unsafe { System.alloc_zeroed(l) };
            if !p.is_null() { add(l.size()); }
            p
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            unsafe { System.dealloc(p, l) };
            LIVE.fetch_sub(l.size(), Relaxed);
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            let q = unsafe { System.realloc(p, l, n) };
            if !q.is_null() {
                LIVE.fetch_sub(l.size(), Relaxed);
                add(n);
            }
            q
        }
    }
    #[global_allocator]
    static GLOBAL: Counting = Counting;
}
use std::io::{BufRead, Write};

use chrono::DateTime;
use chrono_tz::Tz;
use eos_genetic::genetic;
use eos_genetic::numpy::{DotKernel, NumericProfile};
use eos_genetic::params::GeneticOptimizationParameters;
use eos_genetic::settings::{GeneticSettings, RunConfig};
use serde_json::{Value, json};

fn parse_dt(s: &str, tz: Tz) -> DateTime<Tz> {
    let d = DateTime::parse_from_rfc3339(s).expect("datetime");
    if d.offset().local_minus_utc() == 0 { d.with_timezone(&chrono_tz::UTC) } else { d.with_timezone(&tz) }
}

fn rates(v: &Value) -> Option<Vec<f64>> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
}

fn one(job: Value) -> Result<Value, String> {
    let params = GeneticOptimizationParameters::from_json_value(job["params"].clone())?;
    let run = &job["run"];
    let genetic: GeneticSettings = serde_json::from_value(run["genetic"].clone()).map_err(|e| e.to_string())?;
    let tz: Tz = run["timezone"].as_str().unwrap_or("Europe/Berlin").parse().map_err(|_| "tz".to_string())?;
    let cfg = RunConfig {
        genetic,
        prediction_hours: run["prediction_hours"].as_i64().unwrap_or(48),
        direct_marketing_enabled: run["direct_marketing_enabled"].as_bool().unwrap_or(false),
        timezone: tz,
        start_datetime: parse_dt(run["start_datetime"].as_str().ok_or("start")?, tz),
        observation_datetime: parse_dt(run["observation_datetime"].as_str().ok_or("obs")?, tz),
        fallback_battery_charge_rates: rates(&run["fallback_battery_charge_rates"]),
        fallback_battery_grid_export_rates: rates(&run["fallback_battery_grid_export_rates"]),
        fallback_ev_charge_rates: rates(&run["fallback_ev_charge_rates"]),
        last_solution: None,
        dot_kernel: DotKernel::Sequential,
        threads: 1,
    };
    let t0 = std::time::Instant::now();
    let sol = genetic::optimize_ems(&params, &cfg, job["generations"].as_i64(), job["individuals"].as_i64(), NumericProfile::RELEASE)?;
    let el = t0.elapsed().as_secs_f64();
    let first = |v: &[f64]| v.first().copied();
    Ok(json!({
        "ok": true, "el": el, "eval_s": sol.eval_seconds, "evaluations": sol.evaluations,
        "best": sol.fitness_history.min.last(),
        "net_euro": sol.result.total_cost - sol.result.total_revenue - sol.terminal_value.credited_euro,
        "dc_charge0": first(&sol.dc_charge), "discharge_allowed0": first(&sol.discharge_allowed),
        "battery_grid_export_factor0": first(&sol.battery_grid_export_factor),
        "ev_charge_hours_float0": sol.ev_charge_hours_float.as_ref().and_then(|v| v.first().copied()),
        "has_ev_float": sol.ev_charge_hours_float.is_some(),
        "cache_keys": sol.fitness_history.cache_keys, "grid_consumption0": first(&sol.result.import), "grid_feed_in0": first(&sol.result.feedin),
        "start_solution": sol.start_solution,
    }))
}

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        #[cfg(feature = "count")]
        let (live0, n0) = { let l = count::LIVE.load(std::sync::atomic::Ordering::Relaxed); count::PEAK.store(l, std::sync::atomic::Ordering::Relaxed); (l, count::N.load(std::sync::atomic::Ordering::Relaxed)) };
        #[allow(unused_mut)]
        let mut r = match serde_json::from_str::<Value>(&line) {
            Ok(job) => one(job).unwrap_or_else(|e| json!({"ok": false, "error": e})),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        };
        #[cfg(feature = "count")]
        {
            use std::sync::atomic::Ordering::Relaxed;
            r["mem"] = json!({"live0_kb": live0 / 1024, "live_kb": count::LIVE.load(Relaxed) / 1024, "peak_kb": count::PEAK.load(Relaxed) / 1024, "allocs": count::N.load(Relaxed) - n0});
        }
        let _ = writeln!(out, "{r}");
        let _ = out.flush();
    }
}
