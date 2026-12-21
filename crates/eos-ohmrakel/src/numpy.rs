//! Kleine NumPy-Nachbildungen (bitgleich): `numpy.mean` einer zusammenhängenden float64-Reihe.
//! Dieselbe Rechnung wie `pairwise_sum` in `eos-genetic` (`DOUBLE_pairwise_sum`); die Crate hängt nicht von ihr ab.

/// `numpy.mean` über eine float64-Reihe (paarweise Summe, dann `/ n`).
pub fn np_mean(a: &[f64]) -> f64 {
    fn pairwise(a: &[f64]) -> f64 {
        let n = a.len();
        if n < 8 {
            let mut res = 0.0;
            for x in a {
                res += x;
            }
            res
        } else if n <= 128 {
            let mut r = [a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]];
            let mut i = 8;
            while i < n - (n % 8) {
                for (j, rj) in r.iter_mut().enumerate() {
                    *rj += a[i + j];
                }
                i += 8;
            }
            let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
            while i < n {
                res += a[i];
                i += 1;
            }
            res
        } else {
            let mut n2 = n / 2;
            n2 -= n2 % 8;
            pairwise(&a[..n2]) + pairwise(&a[n2..])
        }
    }
    pairwise(a) / a.len() as f64
}
