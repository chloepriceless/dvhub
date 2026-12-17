pub mod appliance;
pub mod inverter;
pub mod storage;
pub mod thermal;

/// `max(a, b)` wie in Python und numba: `b` nur, wenn `b > a` (Gleichstand, ±0 und NaN behalten `a`).
#[inline(always)]
pub fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// `min(a, b)` wie in Python und numba: `b` nur, wenn `b < a`.
#[inline(always)]
pub fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}
