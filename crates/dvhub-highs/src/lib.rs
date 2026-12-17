//! Dünner, sicherer Mantel um die C-Schnittstelle von HiGHS 1.12.0, aufgerufen wie scipy `linprog(method="highs")`.
//! Optionen wie scipy `_linprog_highs`/`_highs_wrapper`: presolve="on", simplex_strategy=1 (dual), highs_debug_level=0,
//! Ausgabe aus, optional time_limit. Zeilenform: lhs <= A x <= rhs, Spaltenform (CSC).
use std::ffi::{CString, c_char, c_double, c_int, c_void};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::Instant;

unsafe extern "C" {
    fn Highs_create() -> *mut c_void;
    fn Highs_destroy(h: *mut c_void);
    fn Highs_setBoolOptionValue(h: *mut c_void, o: *const c_char, v: c_int) -> c_int;
    fn Highs_setIntOptionValue(h: *mut c_void, o: *const c_char, v: c_int) -> c_int;
    #[cfg(test)]
    fn Highs_getIntOptionValue(h: *const c_void, o: *const c_char, v: *mut c_int) -> c_int;
    fn Highs_setDoubleOptionValue(h: *mut c_void, o: *const c_char, v: c_double) -> c_int;
    fn Highs_setStringOptionValue(h: *mut c_void, o: *const c_char, v: *const c_char) -> c_int;
    #[allow(clippy::too_many_arguments)]
    fn Highs_passLp(
        h: *mut c_void,
        nc: c_int,
        nr: c_int,
        nz: c_int,
        fmt: c_int,
        sense: c_int,
        off: c_double,
        cost: *const c_double,
        cl: *const c_double,
        cu: *const c_double,
        rl: *const c_double,
        ru: *const c_double,
        st: *const c_int,
        ix: *const c_int,
        val: *const c_double,
    ) -> c_int;
    fn Highs_run(h: *mut c_void) -> c_int;
    fn Highs_getModelStatus(h: *const c_void) -> c_int;
    fn Highs_getSolution(h: *const c_void, cv: *mut c_double, cd: *mut c_double, rv: *mut c_double, rd: *mut c_double) -> c_int;
    fn Highs_getObjectiveValue(h: *const c_void) -> c_double;
    fn Highs_version() -> *const c_char;
    fn Highs_githash() -> *const c_char;
}

/// Ein LP in scipy-Form: min c·x, lhs <= A x <= rhs, lb <= x <= ub; A spaltenweise (CSC).
pub struct Lp<'a> {
    pub cost: &'a [f64],
    pub col_lower: &'a [f64],
    pub col_upper: &'a [f64],
    pub row_lower: &'a [f64],
    pub row_upper: &'a [f64],
    pub start: &'a [i32],
    pub index: &'a [i32],
    pub value: &'a [f64],
}

pub struct Solution {
    /// HighsModelStatus (7 = optimal, wie scipy status 0).
    pub model_status: i32,
    pub x: Vec<f64>,
    pub objective: f64,
}

pub const MODEL_STATUS_OPTIMAL: i32 = 7;

pub fn version() -> String {
    let (v, g) = unsafe { (Highs_version(), Highs_githash()) };
    let s =
        |p: *const c_char| if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() };
    format!("{} {}", s(v), s(g))
}

struct Job {
    cost: Vec<f64>,
    col_lower: Vec<f64>,
    col_upper: Vec<f64>,
    row_lower: Vec<f64>,
    row_upper: Vec<f64>,
    start: Vec<i32>,
    index: Vec<i32>,
    value: Vec<f64>,
    /// Frist als Zeitpunkt (Abgabe + Zeitgrenze): Wartezeit in der Schlange zählt mit.
    deadline: Option<Instant>,
    reply: Sender<Option<Solution>>,
}

/// Wie im Original (`heatplan._SOLVER_THREAD`): HiGHS hält Zustand des Aufgabenplaners je Thread und stürzt ab, wenn ein
/// Thread endet, der gelöst hat, oder wenn gleichzeitig gelöst wird. Darum löst ein einziger Arbeiter, der nie endet; die
/// Aufrufer (kurzlebige Suchthreads) kommen der Reihe nach dran.
fn worker() -> Option<Sender<Job>> {
    static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);
    let mut slot = WORKER.lock().ok()?;
    if slot.is_none() {
        let (sender, receiver) = channel::<Job>();
        // Schlägt der Start fehl (z. B. kurzzeitig kein Thread frei), bleibt der Platz leer: der nächste Aufruf versucht es neu.
        std::thread::Builder::new()
            .name("heatplan-highs".to_string())
            .spawn(move || {
                for job in receiver {
                    let lp = Lp {
                        cost: &job.cost,
                        col_lower: &job.col_lower,
                        col_upper: &job.col_upper,
                        row_lower: &job.row_lower,
                        row_upper: &job.row_upper,
                        start: &job.start,
                        index: &job.index,
                        value: &job.value,
                    };
                    let limit = job.deadline.map(|d| remaining_s(d, Instant::now()));
                    let _ = job.reply.send(solve_here(&lp, limit));
                }
            })
            .ok()?;
        *slot = Some(sender);
    }
    slot.clone()
}

/// Verbleibende Zeit bis `deadline` [s], mindestens 1 ms wie im Original (`max(t, 1e-3)`).
fn remaining_s(deadline: Instant, now: Instant) -> f64 {
    deadline.saturating_duration_since(now).as_secs_f64().max(1e-3)
}

/// Löst das LP mit den Einstellungen von scipy `linprog(method="highs")` auf dem Arbeiter-Thread; `time_limit_s` nur,
/// wenn gesetzt. `None`: das LP ist ungültig, HiGHS meldet einen Fehler oder der Arbeiter fehlt.
pub fn solve(lp: &Lp<'_>, time_limit_s: Option<f64>) -> Option<Solution> {
    let (reply, answer) = channel();
    let job = Job {
        cost: lp.cost.to_vec(),
        col_lower: lp.col_lower.to_vec(),
        col_upper: lp.col_upper.to_vec(),
        row_lower: lp.row_lower.to_vec(),
        row_upper: lp.row_upper.to_vec(),
        start: lp.start.to_vec(),
        index: lp.index.to_vec(),
        value: lp.value.to_vec(),
        deadline: time_limit_s.map(|t| {
            Instant::now() + std::time::Duration::try_from_secs_f64(t.max(0.0)).unwrap_or(std::time::Duration::from_secs(u32::MAX.into()))
        }),
        reply,
    };
    worker()?.send(job).ok()?;
    answer.recv().ok()?
}

/// Optionen wie scipy; `h` muss ein gültiges HiGHS-Objekt sein.
unsafe fn configure(h: *mut c_void, time_limit_s: Option<f64>) -> Option<()> {
    let key = |s: &str| CString::new(s).ok();
    unsafe {
        let (presolve, on) = (key("presolve")?, key("on")?);
        if Highs_setStringOptionValue(h, presolve.as_ptr(), on.as_ptr()) != 0 {
            return None;
        }
        // Ein Thread: HiGHS startet sonst eigene Arbeiter, und ein Fehlstart beim Erzeugen bricht den ganzen Prozess ab.
        for (k, v) in [("highs_debug_level", 0), ("simplex_strategy", 1), ("threads", 1)] {
            if Highs_setIntOptionValue(h, key(k)?.as_ptr(), v) != 0 {
                return None;
            }
        }
        for k in ["log_to_console", "output_flag"] {
            if Highs_setBoolOptionValue(h, key(k)?.as_ptr(), 0) != 0 {
                return None;
            }
        }
        if let Some(t) = time_limit_s
            && Highs_setDoubleOptionValue(h, key("time_limit")?.as_ptr(), t) != 0
        {
            return None;
        }
    }
    Some(())
}

fn solve_here(lp: &Lp<'_>, time_limit_s: Option<f64>) -> Option<Solution> {
    let (nc, nr) = (lp.cost.len(), lp.row_lower.len());
    if lp.col_lower.len() != nc || lp.col_upper.len() != nc || lp.row_upper.len() != nr || lp.start.len() != nc + 1 {
        return None;
    }
    let nz = lp.value.len();
    if lp.index.len() != nz {
        return None;
    }
    unsafe {
        let h = Highs_create();
        if h.is_null() {
            return None;
        }
        let ok = (|| {
            configure(h, time_limit_s)?;
            // kColwise = 1, kMinimize = 1
            if Highs_passLp(
                h,
                nc as c_int,
                nr as c_int,
                nz as c_int,
                1,
                1,
                0.0,
                lp.cost.as_ptr(),
                lp.col_lower.as_ptr(),
                lp.col_upper.as_ptr(),
                lp.row_lower.as_ptr(),
                lp.row_upper.as_ptr(),
                lp.start.as_ptr(),
                lp.index.as_ptr(),
                lp.value.as_ptr(),
            ) == -1
            {
                return None;
            }
            if Highs_run(h) == -1 {
                return None;
            }
            let model_status = Highs_getModelStatus(h);
            let mut x = vec![0.0; nc];
            let mut cd = vec![0.0; nc];
            let mut rv = vec![0.0; nr];
            let mut rd = vec![0.0; nr];
            if model_status == MODEL_STATUS_OPTIMAL
                && Highs_getSolution(h, x.as_mut_ptr(), cd.as_mut_ptr(), rv.as_mut_ptr(), rd.as_mut_ptr()) == -1
            {
                return None;
            }
            Some(Solution { model_status, x, objective: Highs_getObjectiveValue(h) })
        })();
        Highs_destroy(h);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn restzeit_zaehlt_ab_abgabe_und_hat_ein_minimum() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(5);
        assert!((remaining_s(deadline, start + Duration::from_secs(2)) - 3.0).abs() < 1e-9);
        assert_eq!(remaining_s(deadline, start + Duration::from_secs(9)), 1e-3);
    }

    #[test]
    fn highs_laeuft_mit_einem_thread() {
        let mut n = 0;
        unsafe {
            let h = Highs_create();
            assert_eq!(Highs_getIntOptionValue(h, c"threads".as_ptr(), &mut n), 0);
            assert_eq!(n, 0, "Vorgabe von HiGHS: automatisch");
            assert!(configure(h, None).is_some());
            assert_eq!(Highs_getIntOptionValue(h, c"threads".as_ptr(), &mut n), 0);
            assert_eq!(n, 1);
            Highs_destroy(h);
        }
    }

    #[test]
    fn version_ist_scipy_fassung() {
        let v = version();
        assert!(v.starts_with("1.12.0"), "{v}");
        assert!(v.contains("4f96ee8"), "{v}");
    }

    #[test]
    fn kleines_lp() {
        // min -x0 - 2 x1, x0 + x1 <= 4, x0 - x1 >= -2, 0 <= x <= 3  -> x = (1, 3), Zielwert -7
        let inf = f64::INFINITY;
        let lp = Lp {
            cost: &[-1.0, -2.0],
            col_lower: &[0.0, 0.0],
            col_upper: &[3.0, 3.0],
            row_lower: &[-inf, -2.0],
            row_upper: &[4.0, inf],
            start: &[0, 2, 4],
            index: &[0, 1, 0, 1],
            value: &[1.0, 1.0, 1.0, -1.0],
        };
        let s = solve(&lp, None).expect("LP muss laufen");
        assert_eq!(s.model_status, MODEL_STATUS_OPTIMAL);
        assert_eq!(s.x, vec![1.0, 3.0]);
        assert_eq!(s.objective, -7.0);
    }
}
