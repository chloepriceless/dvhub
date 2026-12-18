//! Kleine lineare Algebra, bitgleich zu numpy 2.4 / scipy 1.17 mit OpenBLAS 0.3.31 (Kern NEOVERSEN1, aarch64).
//!
//! Die Wärmeplanung rechnet ihre Matrizen (`scipy.linalg.expm`, `numpy.linalg.solve`) mit LAPACK/BLAS. Damit das Ergebnis
//! Bit für Bit gleich ist, folgt dieser Port der Rechenfolge der Bibliotheken – gemessen gegen die echten Bibliotheken
//! im Python-Image (`eos-sammel-test3:fab6332f9d8f`), nicht aus dem Gedächtnis:
//!
//! - `dgemm` (und numpys `@`) für Matrizen dieser Größe: je Element eine Kette `fma` über `k` aufsteigend ab 0;
//!   mit `beta ≠ 0` zuerst `beta·C` (gerundet), dann `+ acc`.
//! - scipy `expm` (`_matfuncs_expm.c`): die elementweisen Pade-Summen sind **nicht** gefusioniert (`-ffp-contract=off`).
//! - `dgetrf` = OpenBLAS `getf2` (linksläufig): Skalarprodukte mit `fma`, Spaltenaktualisierung als `axpy` mit `fma`,
//!   Pivotspalte mit dem Kehrwert des Pivots multipliziert.
//! - `dgetrs('T')` mit mehreren rechten Seiten (`expm`): `trsm`-Kerne, Diagonale als Kehrwert, Aktualisierung mit `fma`,
//!   Blöcke 8/4/2/1 wie `trsm_kernel_LT/LN`.
//! - `dgesv` mit einer rechten Seite (`numpy.linalg.solve` auf einem Vektor): `trsv`, Division durch die Diagonale,
//!   `axpy` mit `fma`.
//!
//! Alles gilt nur für die Größen, die vorkommen (n ≤ 8 bei `expm`, ein Block der Kerne); größere Matrizen lehnt
//! [`expm`] mit einem Fehler ab, statt etwas Ungemessenes zu behaupten.

/// Größte unterstützte Seitenlänge der Matrix (ein `trsm`-Block von 8 Zeilen).
const MAX_N: usize = 8;

fn fma(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}

/// `dgemm("N","N")` auf Spaltenspeicher: `R = alpha·P·Q + beta·R` für n×n; Speicher als flache Felder.
fn gemm(n: usize, alpha: f64, p: &[f64], q: &[f64], beta: f64, r: &mut [f64]) {
    let mut acc_all = vec![0.0f64; n * n];
    for j in 0..n {
        for i in 0..n {
            let mut acc = 0.0;
            for k in 0..n {
                acc = fma(p[i + n * k], q[k + n * j], acc);
            }
            acc_all[i + n * j] = acc;
        }
    }
    for idx in 0..n * n {
        if beta == 0.0 {
            r[idx] = alpha * acc_all[idx];
        } else {
            let c = beta * r[idx];
            r[idx] = if alpha != 1.0 { fma(alpha, acc_all[idx], c) } else { c + acc_all[idx] };
        }
    }
}

/// `dgemv("N")` mit `alpha = 1`, `beta = 0`: `y = A·x` (Spaltenspeicher, Spalten aufsteigend, `fma`).
fn gemv_n(n: usize, a: &[f64], x: &[f64]) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let mut acc = 0.0;
            for j in 0..n {
                acc = fma(a[i + n * j], x[j], acc);
            }
            acc
        })
        .collect()
}

fn norm1(a: &[f64], n: usize) -> f64 {
    let mut work: Vec<f64> = (0..n).map(|i| a[i].abs()).collect();
    for i in 1..n {
        for (j, w) in work.iter_mut().enumerate() {
            *w += a[i * n + j].abs();
        }
    }
    let mut t = 0.0;
    for w in work {
        if w > t {
            t = w;
        }
    }
    t
}

/// C-`ceil(log2(x)/d)` wie `(int)ceil(...)`.
fn ceil_i(x: f64) -> i64 {
    x.ceil() as i64
}

/// scipy `pick_pade_structure_d`: wählt Grad `m` und Skalierung `s`, füllt die Potenzen `Am[1..]` und skaliert bei `s > 0`.
#[allow(clippy::excessive_precision)] // Zahlen unverändert aus scipy (`_matfuncs_expm.c`)
fn pick_pade_structure(am: &mut [f64], n: usize) -> (usize, i64) {
    let n2 = n * n;
    let theta = [1.495585217958292e-002, 2.539398330063230e-001, 9.504178996162932e-001, 2.097847961257068e+000, 4.250000000000000e+000];
    let coeff = [1.1191048088221578e-11, 1.1167770708198077e-06, 4.9826124310493469e-01, 6.5662862500000000e+05, 1.2573361865339437e+19];
    let mut work = vec![0.0f64; 2 * n];
    for w in work.iter_mut().take(n) {
        *w = 1.0;
    }
    let mut abs_a: Vec<f64> = am[..n2].iter().map(|x| x.abs()).collect();
    let y = gemv_n(n, &abs_a, &work[..n]);
    work[n..].copy_from_slice(&y);
    let mut norm_a = 0.0;
    for i in 0..n {
        if work[n + i] > norm_a {
            norm_a = work[n + i];
        }
    }
    let mul = |am: &mut [f64], p: usize, q: usize, r: usize| {
        let (pp, qq) = (am[p * n2..(p + 1) * n2].to_vec(), am[q * n2..(q + 1) * n2].to_vec());
        gemm(n, 1.0, &pp, &qq, 0.0, &mut am[r * n2..(r + 1) * n2]);
    };
    mul(am, 0, 0, 1);
    mul(am, 1, 1, 2);
    mul(am, 2, 1, 3);
    let d4 = norm1(&am[2 * n2..3 * n2], n).powf(0.25);
    let d6 = norm1(&am[3 * n2..4 * n2], n).powf(1.0 / 6.0);
    let eta0 = d4.max(d6);
    let eta1 = eta0;
    // Wechselnde Matrix-Vektor-Produkte; `work[n..]` ist am Ende das jüngste Ergebnis.
    let spin = |work: &mut [f64], abs_a: &[f64], k: usize| -> f64 {
        for _ in 0..k {
            let y = gemv_n(n, abs_a, &work[n..2 * n]);
            work[..n].copy_from_slice(&y);
            let y = gemv_n(n, abs_a, &work[..n]);
            work[n..].copy_from_slice(&y);
        }
        let mut t = 0.0;
        for i in 0..n {
            if work[n + i] > t {
                t = work[n + i];
            }
        }
        t
    };
    let lm_of = |temp: f64, c: f64, d: f64, norm_a: f64| -> i64 { ceil_i((temp / norm_a / c).log2() / d).max(0) };
    let temp = spin(&mut work, &abs_a, 3);
    if eta0 < theta[0] && lm_of(temp, coeff[0], 6.0, norm_a) == 0 {
        return (3, 0);
    }
    let temp = spin(&mut work, &abs_a, 2);
    if eta1 < theta[1] && lm_of(temp, coeff[1], 10.0, norm_a) == 0 {
        return (5, 0);
    }
    mul(am, 2, 2, 4);
    let d8 = norm1(&am[4 * n2..5 * n2], n).powf(0.125);
    let eta2 = d6.max(d8);
    let temp = spin(&mut work, &abs_a, 2);
    if eta2 < theta[2] && lm_of(temp, coeff[2], 14.0, norm_a) == 0 {
        return (7, 0);
    }
    let temp = spin(&mut work, &abs_a, 2);
    if eta2 < theta[3] && lm_of(temp, coeff[3], 18.0, norm_a) == 0 {
        return (9, 0);
    }
    mul(am, 3, 2, 4);
    let d10 = norm1(&am[4 * n2..5 * n2], n).powf(0.1);
    let eta3 = d8.max(d10);
    let eta4 = eta2.min(eta3);
    let mut s = ceil_i((eta4 / theta[4]).log2()).max(0);
    if s != 0 {
        let two_pow_s = 2.0f64.powf(-(s as f64));
        for x in abs_a.iter_mut() {
            *x *= two_pow_s;
        }
        let two_pow_s = 2.0f64.powf(-19.0 * s as f64);
        for w in work[n..].iter_mut() {
            *w *= two_pow_s;
        }
        norm_a *= 2.0f64.powf(-(s as f64));
    }
    let temp = spin(&mut work, &abs_a, 4);
    let lm = ceil_i((temp / norm_a / coeff[4]).log2() / 26.0);
    s += lm.max(0);
    if s != 0 {
        let sf = s as f64;
        let (s0, s1, s2, s3) = (2.0f64.powf(-sf), 4.0f64.powf(-sf), 16.0f64.powf(-sf), 64.0f64.powf(-sf));
        for k in 0..n2 {
            am[k] *= s0;
            am[n2 + k] *= s1;
            am[2 * n2 + k] *= s2;
            am[3 * n2 + k] *= s3;
        }
    }
    (13, s)
}

/// OpenBLAS `getf2` (dgetrf für kleine n), Spaltenspeicher; liefert die Pivotzeilen (0-basiert) oder `None` bei Singularität.
fn getf2(a: &mut [f64], n: usize) -> Option<Vec<usize>> {
    let mut ipiv = vec![0usize; n];
    let mut singular = false;
    for j in 0..n {
        let b = j * n;
        for (i, &ip) in ipiv.iter().enumerate().take(j) {
            if ip != i {
                a.swap(b + i, b + ip);
            }
        }
        for i in 1..j {
            let mut acc = 0.0;
            for k in 0..i {
                acc = fma(a[i + n * k], a[b + k], acc);
            }
            a[b + i] -= acc;
        }
        if j > 0 {
            for k in 0..j {
                let t = -a[b + k];
                for i in j..n {
                    a[b + i] = fma(t, a[i + n * k], a[b + i]);
                }
            }
        }
        let mut jp = j;
        let mut mx = a[b + j].abs();
        for i in j + 1..n {
            if a[b + i].abs() > mx {
                mx = a[b + i].abs();
                jp = i;
            }
        }
        ipiv[j] = jp;
        let t1 = a[b + jp];
        if t1 != 0.0 {
            if jp != j {
                for k in 0..=j {
                    a.swap(j + n * k, jp + n * k);
                }
            }
            if j + 1 < n {
                let r = 1.0 / t1;
                for i in j + 1..n {
                    a[b + i] *= r;
                }
            }
        } else {
            singular = true;
        }
    }
    if singular { None } else { Some(ipiv) }
}

/// Zeilenblöcke des `trsm_kernel_LT` (aufsteigend): volle Blöcke zu 8, dann 4, 2, 1.
fn blocks_lt(m: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while m - pos >= 8 {
        out.push((pos, 8));
        pos += 8;
    }
    let mut i = 4;
    while i > 0 {
        if m & i != 0 {
            out.push((pos, i));
            pos += i;
        }
        i >>= 1;
    }
    out
}

/// Zeilenblöcke des `trsm_kernel_LN` (absteigend): Reste 1, 2, 4 von unten, dann volle Blöcke zu 8 von unten.
fn blocks_ln(m: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 1;
    while i < 8 {
        if m & i != 0 {
            out.push(((m & !(i - 1)) - i, i));
        }
        i *= 2;
    }
    let full = m >> 3;
    if full > 0 {
        let mut pos = (m & !7) - 8;
        for _ in 0..full {
            out.push((pos, 8));
            pos = pos.wrapping_sub(8);
        }
    }
    out
}

/// `dgetrs('T')` für `nrhs` rechte Seiten (Spaltenspeicher), `A = P·L·U` aus [`getf2`]: löst `Aᵀ·X = B`.
fn getrs_t(a: &[f64], ipiv: &[usize], b: &mut [f64], n: usize, nrhs: usize) {
    let inv: Vec<f64> = (0..n).map(|i| 1.0 / a[i + n * i]).collect();
    for c in 0..nrhs {
        let x = &mut b[c * n..(c + 1) * n];
        // Uᵀ·y = b (unten, nicht-eins): Vorwärtssubstitution, Block für Block.
        for (s, sz) in blocks_lt(n) {
            if s > 0 {
                for r in s..s + sz {
                    let mut acc = 0.0;
                    for k in 0..s {
                        acc = fma(a[k + n * r], x[k], acc);
                    }
                    x[r] = fma(-1.0, acc, x[r]);
                }
            }
            for i in s..s + sz {
                let bb = x[i] * inv[i];
                x[i] = bb;
                for k in i + 1..s + sz {
                    x[k] = fma(-bb, a[i + n * k], x[k]);
                }
            }
        }
        // Lᵀ·z = y (oben, eins auf der Diagonale): Rücksubstitution.
        for (s, sz) in blocks_ln(n) {
            let e = s + sz;
            if n > e {
                for r in s..e {
                    let mut acc = 0.0;
                    for k in e..n {
                        acc = fma(a[k + n * r], x[k], acc);
                    }
                    x[r] = fma(-1.0, acc, x[r]);
                }
            }
            for i in (s..e).rev() {
                let bb = x[i];
                for k in s..i {
                    x[k] = fma(-bb, a[i + n * k], x[k]);
                }
            }
        }
        for i in (0..n).rev() {
            let ip = ipiv[i];
            if ip != i {
                x.swap(i, ip);
            }
        }
    }
}

/// scipy `pade_UV_calc_d`: Zähler/Nenner des Pade-Bruchs, dann `(V-U)⁻¹·U` über LU. Ergebnis in `Am[0]` (Zeilenspeicher).
fn pade_uv_calc(am: &mut [f64], n: usize, m: usize) -> Result<(), String> {
    let n2 = n * n;
    let diag = |i: usize| i * n + i;
    match m {
        3 => {
            let b = [120.0, 60.0, 12.0];
            let (a0, a1) = (am[..n2].to_vec(), am[n2..2 * n2].to_vec());
            am[3 * n2..4 * n2].copy_from_slice(&a0);
            let mut u = a0.clone();
            gemm(n, 1.0, &a1, &a0, b[1], &mut u);
            am[3 * n2..4 * n2].copy_from_slice(&u);
            for k in 0..n2 {
                am[n2 + k] *= b[2];
            }
            for i in 0..n {
                am[n2 + diag(i)] += b[0];
            }
        }
        5 => {
            let b = [30240.0, 15120.0, 3360.0, 420.0, 30.0];
            for k in 0..n2 {
                am[4 * n2 + k] = am[2 * n2 + k] + b[3] * am[n2 + k];
            }
            for i in 0..n {
                am[4 * n2 + diag(i)] += b[1];
            }
            let (p, q) = (am[4 * n2..5 * n2].to_vec(), am[..n2].to_vec());
            gemm(n, 1.0, &p, &q, 0.0, &mut am[3 * n2..4 * n2]);
            for k in 0..n2 {
                am[n2 + k] = b[4] * am[2 * n2 + k] + b[2] * am[n2 + k];
            }
            for i in 0..n {
                am[n2 + diag(i)] += b[0];
            }
        }
        7 => {
            let b = [17297280.0, 8648640.0, 1995840.0, 277200.0, 25200.0, 1512.0, 56.0];
            for k in 0..n2 {
                am[4 * n2 + k] = am[3 * n2 + k] + b[5] * am[2 * n2 + k] + b[3] * am[n2 + k];
            }
            for i in 0..n {
                am[4 * n2 + diag(i)] += b[1];
            }
            for k in 0..n2 {
                am[n2 + k] = b[6] * am[3 * n2 + k] + b[4] * am[2 * n2 + k] + b[2] * am[n2 + k];
            }
            for i in 0..n {
                am[n2 + diag(i)] += b[0];
            }
            let (p, q) = (am[4 * n2..5 * n2].to_vec(), am[..n2].to_vec());
            gemm(n, 1.0, &p, &q, 0.0, &mut am[3 * n2..4 * n2]);
        }
        9 => {
            let b = [17643225600.0, 8821612800.0, 2075673600.0, 302702400.0, 30270240.0, 2162160.0, 110880.0, 3960.0, 90.0];
            for k in 0..n2 {
                let (t1, t2) = (am[4 * n2 + k], am[n2 + k]);
                am[4 * n2 + k] = t1 + b[7] * am[3 * n2 + k] + b[5] * am[2 * n2 + k] + b[3] * t2;
                am[n2 + k] = b[8] * t1 + b[6] * am[3 * n2 + k] + b[4] * am[2 * n2 + k] + b[2] * t2;
            }
            for i in 0..n {
                am[4 * n2 + diag(i)] += b[1];
                am[n2 + diag(i)] += b[0];
            }
            let (p, q) = (am[4 * n2..5 * n2].to_vec(), am[..n2].to_vec());
            gemm(n, 1.0, &p, &q, 0.0, &mut am[3 * n2..4 * n2]);
        }
        13 => {
            let b = [
                64764752532480000.0,
                32382376266240000.0,
                7771770303897600.0,
                1187353796428800.0,
                129060195264000.0,
                10559470521600.0,
                670442572800.0,
                33522128640.0,
                1323241920.0,
                40840800.0,
                960960.0,
                16380.0,
                182.0,
            ];
            let mut work = vec![0.0f64; n2];
            for k in 0..n2 {
                let (t1, t2, t3) = (am[n2 + k], am[2 * n2 + k], am[3 * n2 + k]);
                am[2 * n2 + k] = b[7] * t3 + b[5] * t2 + b[3] * t1;
                am[4 * n2 + k] = b[12] * t3 + b[10] * t2 + b[8] * t1;
                am[n2 + k] = b[6] * t3 + b[4] * t2 + b[2] * t1;
                work[k] = t3 + b[11] * t2 + b[9] * t1;
            }
            for i in 0..n {
                am[2 * n2 + diag(i)] += b[1];
                am[n2 + diag(i)] += b[0];
            }
            // V = P·Q + R
            let (p, q) = (am[4 * n2..5 * n2].to_vec(), am[3 * n2..4 * n2].to_vec());
            gemm(n, 1.0, &p, &q, 1.0, &mut am[n2..2 * n2]);
            // U = K·(L·M + N)
            gemm(n, 1.0, &work, &q, 1.0, &mut am[2 * n2..3 * n2]);
            let (p, q) = (am[2 * n2..3 * n2].to_vec(), am[..n2].to_vec());
            gemm(n, 1.0, &p, &q, 1.0, &mut am[3 * n2..4 * n2]);
        }
        other => return Err(format!("expm: Grad {other} unbekannt")),
    }
    // (V-U)·X = U lösen, X = I + 2·X.
    for k in 0..n2 {
        am[n2 + k] -= am[3 * n2 + k];
    }
    for i in 0..n {
        for j in 0..n {
            am[2 * n2 + i * n + j] = am[3 * n2 + j * n + i];
        }
    }
    let mut lu = am[n2..2 * n2].to_vec();
    let ipiv = getf2(&mut lu, n).ok_or("expm: singuläre Matrix im Pade-Nenner")?;
    am[n2..2 * n2].copy_from_slice(&lu);
    let mut x = am[2 * n2..3 * n2].to_vec();
    getrs_t(&lu, &ipiv, &mut x, n, n);
    for v in x.iter_mut() {
        *v *= 2.0;
    }
    for i in 0..n {
        x[i * n + i] += 1.0;
    }
    for i in 0..n {
        for j in 0..n {
            am[i * n + j] = x[j * n + i];
        }
    }
    Ok(())
}

/// `scipy.linalg.expm` für eine allgemeine (weder diagonale noch dreieckige) n×n-Matrix im Zeilenspeicher.
///
/// Diagonale Matrizen (u. a. die Nullmatrix) liefern `diag(exp(d))` wie scipy; dreieckige Matrizen nimmt scipy über einen
/// eigenen Zweig, der hier nicht gemessen ist: Fehler.
pub fn expm(a: &[f64], n: usize) -> Result<Vec<f64>, String> {
    if n == 0 || a.len() != n * n {
        return Err("expm: Matrix nicht quadratisch".into());
    }
    if n > MAX_N {
        return Err(format!("expm: n = {n} ist nicht gemessen (höchstens {MAX_N})"));
    }
    if n == 1 {
        return Ok(vec![a[0].exp()]);
    }
    let (mut lower, mut upper) = (false, false);
    for i in 0..n {
        for j in 0..n {
            if a[i * n + j] != 0.0 {
                if i > j {
                    lower = true;
                }
                if j > i {
                    upper = true;
                }
            }
        }
    }
    if !lower && !upper {
        let mut out = vec![0.0; n * n];
        for i in 0..n {
            out[i * n + i] = a[i * n + i].exp();
        }
        return Ok(out);
    }
    if !lower || !upper {
        return Err("expm: dreieckige Matrix ist nicht gemessen".into());
    }
    let n2 = n * n;
    let mut am = vec![0.0f64; 5 * n2];
    am[..n2].copy_from_slice(a);
    let (m, s) = pick_pade_structure(&mut am, n);
    pade_uv_calc(&mut am, n, m)?;
    let mut out = am[..n2].to_vec();
    for _ in 0..s {
        let mut next = vec![0.0; n2];
        for i in 0..n {
            for j in 0..n {
                let mut acc = 0.0;
                for k in 0..n {
                    acc = fma(out[i * n + k], out[k * n + j], acc);
                }
                next[i * n + j] = acc;
            }
        }
        out = next;
    }
    Ok(out)
}

/// `numpy.linalg.solve(A, b)` für n×n-`A` (Zeilenspeicher) und einen Vektor `b` (`dgesv`, eine rechte Seite).
pub fn solve(a_rows: &[f64], b: &[f64], n: usize) -> Result<Vec<f64>, String> {
    if a_rows.len() != n * n || b.len() != n {
        return Err("solve: Maße passen nicht".into());
    }
    let mut a = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..n {
            a[i + n * j] = a_rows[i * n + j];
        }
    }
    let ipiv = getf2(&mut a, n).ok_or("Singular matrix")?;
    let mut x = b.to_vec();
    for (i, &ip) in ipiv.iter().enumerate() {
        if ip != i {
            x.swap(i, ip);
        }
    }
    for i in 0..n {
        for k in i + 1..n {
            x[k] = fma(-x[i], a[k + n * i], x[k]);
        }
    }
    for i in (0..n).rev() {
        x[i] /= a[i + n * i];
        for k in 0..i {
            x[k] = fma(-x[i], a[k + n * i], x[k]);
        }
    }
    Ok(x)
}

/// `numpy.mean` über eine zusammenhängende float64-Reihe (paarweise Summation wie `pairwise_sum`, dann `/ n`): eine
/// Quelle in `eos-ohmrakel` (wortgleich, bitgleiche Summationsreihenfolge).
pub use eos_ohmrakel::numpy::np_mean;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // erzeugt mit scipy 1.17.1 / numpy 2.4.6 / OpenBLAS 0.3.31 (NEOVERSEN1) im Image eos-sammel-test3:fab6332f9d8f
    const EXPM: &[(usize, &[u64], &[u64])] = &[
        (
            4,
            &[
                0xbff73d588d39fbec,
                0xbfee860da3a7e0fe,
                0x3ff90d41cc439b6e,
                0x3ffa29aae8fc8a46,
                0x3fb096c885b79e60,
                0x3ffacbc0d8de0020,
                0x3fe67ab83f8ae520,
                0xbff873063bf23a49,
                0x3ffab31ddc504b1a,
                0xbffc5db09f9592d0,
                0xbff9f4a56c81b056,
                0x3ff34dd0fb7e3b76,
                0x3ffc71714c8d2b2c,
                0x3ff16d6f5fb80280,
                0x3ff3ffd8f4bd5770,
                0xbfee5416bf210950,
            ],
            &[
                0x4002a868c81c310c,
                0xc004fc240cc5e3b3,
                0x3ff97433d7380ca8,
                0x4008c16687eab150,
                0xbff307741779318a,
                0x400c82ca8433952e,
                0xbfd91d59031b9f7e,
                0xc00523ccc25aed2e,
                0x4001e9c933795b75,
                0xc0099b5559e6b4d2,
                0x3ff7e0d042908969,
                0x400a2066e30db34a,
                0x40005dedd49bc6d2,
                0xbfecb2d4289d062a,
                0x3ffa60ee9daa1cd8,
                0x4001f378555a1928,
            ],
        ), // m=13 s=0
        (
            5,
            &[
                0x40139a346e74e830,
                0x404202a5aca24640,
                0xc0241a880aedca00,
                0xc03ab7ffd62481ec,
                0xc02ad57207487888,
                0x4039038a7d749c04,
                0xc0422437fc0c576b,
                0x4042a6c4d0d2b0c2,
                0x402a8c918d958010,
                0xc03315934b565bb0,
                0xc042cf3c1ffb84f4,
                0xc0415d02d324b72e,
                0xc03ded0de82720d0,
                0x3ff1fe7319468080,
                0xc021653bdddfae3c,
                0xbfe27ae95c046e00,
                0x4042bf92110bd844,
                0x402339a85a21a074,
                0xc03f1ff76bf2338e,
                0x403d2df8fa615f40,
                0x3ff300fc0139f580,
                0x401f3a9960498cd8,
                0x403a422b446558d4,
                0x4040ad11031e01d2,
                0x4033256fe9a42fb0,
            ],
            &[
                0x43934944783a5157,
                0x435efda7cc75160d,
                0xc39264c0ca6f4bd6,
                0xc397dce42d427cee,
                0xc3a26a741772afb6,
                0x437342d32c09dea2,
                0x433ef34d8e3923ef,
                0xc3725e9bd41a8f0d,
                0xc377d4eb7f56faf3,
                0xc382644d39a2f3e7,
                0xc3847e9d36196f64,
                0xc350775efd6ae656,
                0x43838bc835a44a99,
                0x43895ba58566cc65,
                0x439391d6f1895278,
                0xc37aa8f7e7d787e4,
                0xc3456b7e53a5ac3d,
                0x43796d159fdbc149,
                0x43807e4617bef373,
                0x438974f6dec87975,
                0xc39312a9892f9307,
                0xc35ea5e929844bec,
                0x439230acda1b685a,
                0x43979954034f51ea,
                0x43a236500363367a,
            ],
        ), // m=13 s=3
        (
            4,
            &[
                0xbf45e3c7fa0a575c,
                0xbf558b161ede5b43,
                0x3f401200d54130f4,
                0x3f61ed737ef1823a,
                0x3f49f41244e871a8,
                0xbf60808621f71de7,
                0xbf6789ed7be74141,
                0xbf615b7f2998049e,
                0xbf46b3d1faae2050,
                0xbf61643ceebcf3bc,
                0xbf645035fa89461a,
                0xbf5712b867fbecd5,
                0xbf60c31d25ec9cf2,
                0x3f5662b916d5f508,
                0x3f6836cb73cd5166,
                0x3f4b595a063a5990,
            ],
            &[
                0x3feffa8160bb73d6,
                0xbf557f9d9bbeeaa1,
                0x3f403675fcf26f47,
                0x3f61f004d52c0a6a,
                0x3f4a05aaaec1bd44,
                0x3fefef85fe07365d,
                0xbf67828cd10ae6f5,
                0xbf6152d141f40247,
                0xbf46a5a801bf34b8,
                0xbf615b4e8bee1674,
                0x3fefebb7e7182292,
                0xbf57079ec0a40dd7,
                0xbf60c4799511213e,
                0x3f5657d66b0a2846,
                0x3f682c878fd8ce66,
                0x3ff003657d11339f,
            ],
        ), // m=3 s=0
        (
            4,
            &[
                0x3fde53173e4f2f96,
                0xbfa678b505f28850,
                0xbfcbf9a3fd12d1a2,
                0xbfd44558e9ef6866,
                0xbfcac9eb8be8e180,
                0x3fb8037e2eac7740,
                0x3fa222ad08f93cb0,
                0xbfc1f3c889938958,
                0x3fb8603e86ec2bf0,
                0x3fd551c44b6caeb0,
                0x3fdb937d68410da2,
                0x3fe0e8a3afc9f813,
                0xbfd0baf6d34bf07e,
                0x3fd9e673d7d9b5a6,
                0xbfcfde95020210ae,
                0xbf98227a212c44a0,
            ],
            &[
                0x3ffaba2fa26640ea,
                0xbfc86e870987714c,
                0xbfd2ad39b2720abf,
                0xbfddde9b10a8347c,
                0xbfd084ef6a882600,
                0x3ff17ed0a7cbf5da,
                0x3fb79d664d6849a0,
                0xbfb69c9b6af722c0,
                0x3f529bed8c89ec2c,
                0x3fe1764bcb3c7672,
                0x3ff75c454d4f805d,
                0x3fe33bf222a9325c,
                0xbfd8dee65df58c96,
                0x3fd82b30d2d0bd54,
                0xbfd02be1b5084c55,
                0x3fedfebbff300477,
            ],
        ), // m=9 s=0
        (
            4,
            &[
                0xbf5fd34907e3f772,
                0x3f62176eeb477b0d,
                0x3f5b42f1101ea72a,
                0x3f3e8d27fdf33580,
                0x3f36494c551221f8,
                0xbf63f6a34c83a235,
                0x3f6249d170b63eb3,
                0x3f48206dd8361b38,
                0x3f5f6341c3518302,
                0x3f5d2a82a2ef9ef6,
                0x3f30384e07b19b50,
                0x3f15695412fdd280,
                0xbf647e7753aefb19,
                0xbf5446dc3af61a29,
                0x3f44f897c2d1fc14,
                0xbf54af2e49ddbcc3,
            ],
            &[
                0x3feff01d378b190a,
                0x3f620fce2d505704,
                0x3f5b47fd35282fda,
                0x3f3e8f6584610c93,
                0x3f36513b0d2323d1,
                0x3fefec13945b6987,
                0x3f6245c99c977bac,
                0x3f481672da11bf7f,
                0x3f5f5d4c50984875,
                0x3f5d2affea98025c,
                0x3ff00107554dea65,
                0x3f15b075150d2430,
                0xbf647539a5598dc7,
                0xbf544673a6239ac0,
                0x3f44d8d6b767eaee,
                0x3feff5a7f56f8231,
            ],
        ), // m=3 s=0
        (
            4,
            &[
                0xbfbf6e4d6593d88c,
                0x3fa158b409edfb18,
                0x3f946bfa7af27358,
                0xbfbaf47908cd0297,
                0x3fb774c6fecd9898,
                0xbfb619a5e895c971,
                0xbfc3aef8a6ae02a7,
                0xbfb26f77771118d3,
                0x3fb7d7af4307917c,
                0x3fb83b1fecaa49c8,
                0xbfa28fad0cfe0d38,
                0x3fb414e5891f223c,
                0xbfb89e365c7e2a67,
                0xbfb79711ba798ff4,
                0xbfba93ec3a9d5af6,
                0x3fb43ccd1e732018,
            ],
            &[
                0x3fec8954a370b99b,
                0x3fa28bf5af445e68,
                0x3f95a34040800c10,
                0xbfba9b0e03a04cbb,
                0x3fb465288130dc1d,
                0x3fed4c4356cf4ddd,
                0xbfc1e14bebbe865b,
                0xbfb505b5cde7daea,
                0x3fb615481fbfff2d,
                0x3fb63d4ff46df633,
                0x3fee8cba40cd1bec,
                0x3fb26300f4c28589,
                0xbfba6884e2b52b74,
                0xbfb92f513bffd8c3,
                0xbfb9974baaabc5b7,
                0x3ff16522c8abc682,
            ],
        ), // m=7 s=0
        (
            4,
            &[
                0x3fe84eaccd939050,
                0xbffe6d2126dc268e,
                0x3ffa82fd1f362358,
                0x400212d0b15a6f8e,
                0xc008a63b6beaa4ec,
                0xbfe11ffbfdfdaff8,
                0x3fbdffc48f97e8c0,
                0x4001f948dc12bdb6,
                0x40116997daa3d55d,
                0xc0018f727f7869f8,
                0xc010be0d386b97fc,
                0xc00edfa65fc2614d,
                0xc00b3638b03faeee,
                0x400eb03a7f9e1cde,
                0xc006916b285d11f7,
                0xc00062efbec415c9,
            ],
            &[
                0x401c783d62774cb5,
                0xc00deb51fc2503d6,
                0x3ff41c788c8529b4,
                0x3fea8eeeb2762d0f,
                0xc0398d730f4a4861,
                0x402e7d8c77f633eb,
                0xc0152f24bc8d1280,
                0xbfc5373b96ae43bc,
                0x403e4e5578847ff4,
                0xc031eed14c3106e2,
                0x401935e92b6ab71e,
                0x3fd11da04fc61368,
                0xc042bb498842ceb7,
                0x403653549ff42805,
                0xc01f5e334bc40582,
                0xbfbdbef46daf350b,
            ],
        ), // m=13 s=1
        (
            4,
            &[
                0xbfc4ab3e8847dbf1,
                0x3fc20f159b14bf75,
                0x3f8b6c40cd2e1ae0,
                0x3fc9c17580fc4e01,
                0xbfc05c8a7523e598,
                0xbfc482833a0b8574,
                0x3fc2ae6f01c4a4cb,
                0xbfcb44227bbe8cd7,
                0xbfb516aee8238726,
                0x3fb42247be96565e,
                0xbfb54df5e90c4988,
                0xbfbb3428797c4152,
                0xbfc14afac9bb7e17,
                0x3fb71cfa89d585ca,
                0x3fa5c914803dc754,
                0x3fcbff9e7a5b488b,
            ],
            &[
                0x3fea8c0b844c211d,
                0x3fc06a8b50b913fb,
                0x3f99c724d7599d81,
                0x3fc85cc4b40dbb14,
                0xbfb94095d0b70f49,
                0x3feadeca1ae32b6d,
                0x3fbf88f76e1b179d,
                0xbfce97b90d8e217b,
                0xbfb1b0ea46ff6f02,
                0x3fae7c614b04c899,
                0x3fed7f6558fd88e0,
                0xbfc09d0ada7b3ab0,
                0xbfc2a9d7e8b6af64,
                0x3fb5c1d5eabb0936,
                0x3fa9e25f81c0a6c4,
                0x3ff37657a2c72502,
            ],
        ), // m=7 s=0
        (
            5,
            &[
                0x3fa24c58678acb20,
                0xbf9c2e649007e284,
                0xbfa93c73393269ab,
                0xbfae3eadc49120ec,
                0x3fae48e7548ef8ea,
                0x3fa56cb1465b0e94,
                0xbf9658b7a3f9f720,
                0x3fafe31686ff75c6,
                0xbfa038ca0e92eecf,
                0xbfae62169b66d076,
                0x3f74627d0565cf60,
                0xbf444f622bf5c300,
                0xbfa167bf0f7e7b50,
                0x3f9cc0515db9cd58,
                0x3fa4617d0637b098,
                0x3fae9586108e587e,
                0x3f92e300af408b94,
                0xbf7f05b8a90965e8,
                0x3f7ad8b65e85f420,
                0x3fac2f583494a37e,
                0x3fa0fa490a204ffc,
                0x3fa899cec62e8968,
                0xbfa87325b015692a,
                0xbfa9141fc323b51c,
                0x3fac67e51adcbb96,
            ],
            &[
                0x3ff08eb57d0d2ddc,
                0xbf9b774444f810c7,
                0xbfaa481ab47ae6c5,
                0xbfafc5ae5fd0e509,
                0x3faeb30a0590cdaa,
                0x3fa4a84c4f7abcd3,
                0x3fef3c9e1ec80095,
                0x3faf3f4bfc429ebc,
                0xbf9f0b97674aad34,
                0xbfae0e8e36a2af3a,
                0x3f7a8eca3b37122b,
                0x3f4183521c119ac4,
                0x3feee45632a251c8,
                0x3f9b2496573aa759,
                0x3fa513e50e1c9423,
                0x3fafe1a62b1954b8,
                0x3f934120d6ff7753,
                0xbf83ebd489409ff8,
                0x3ff00c088aac397e,
                0x3fad9b383217e379,
                0x3fa16a177895a437,
                0x3fa887f79c1e4984,
                0xbfa843e69ba45c56,
                0xbfab175939030d03,
                0x3ff0de05aa1ad4bc,
            ],
        ), // m=5 s=0
        (
            4,
            &[
                0x3fb384d5088a9bc8,
                0xbfd9d098d899fbb2,
                0xbfa96a92ecbca5a0,
                0xbfc090be0b4efb7c,
                0xbfd7701fccdee208,
                0xbfe1bd7efe39487d,
                0xbfba15d979507ec4,
                0xbfdd7a6fca553aee,
                0x3fd180e1fd3a1172,
                0xbf9913a589147000,
                0x3fd79e54da5b280e,
                0x3fb3cb53e94b8350,
                0xbfb27aaf7848175c,
                0x3fc28c128fe03ac4,
                0xbfe0e5f068313fdc,
                0xbfbc57066ede2994,
            ],
            &[
                0x3ff2515e49d56205,
                0xbfd56fb04914b6f5,
                0xbf942f396243a4c4,
                0xbfaae5c7cab7acdf,
                0xbfd254cb6f5610f4,
                0x3fe35d3d62c1fd14,
                0x3f9515898879b348,
                0xbfd46db1017ae3c6,
                0x3fd6448dbc0033d6,
                0xbfb2a2f0a9556882,
                0x3ff6ac014a3b9b7c,
                0x3fb4a5c677aeaf11,
                0xbfc68dc17768b800,
                0x3fc10948f17f5f1d,
                0xbfe343db6e4a3e86,
                0x3feb48724f91c785,
            ],
        ), // m=9 s=0
    ];
    const SOLVE: &[(usize, &[u64], &[u64], &[u64])] = &[
        (
            4,
            &[
                0x3fe66378a11c0a58,
                0xbfe7cb8aef5e9f00,
                0x40110a1141535656,
                0x4000f8a007560284,
                0xbfedb65b23ad1250,
                0x400c9ec586d07610,
                0xbffcabcf2386a748,
                0x3ff6e7bb7d872a00,
                0x400bbb847de0de28,
                0x40109b7c62673988,
                0xc0131938c08b64e6,
                0xbfef6d24199eba08,
                0xc00f7c517f32b470,
                0xbfd93aea3283b470,
                0x3fdaebd437b109c0,
                0xc0019074240db182,
            ],
            &[0x3ff389417494ffd8, 0x4016e0fcced4632e, 0x3ff81ad9bbf05180, 0xc015be7057e71aa4],
            &[0xbfc82bdc087f8a1b, 0x3f72bf1fa223027b, 0xbfefa12f3477206c, 0x4004fe717ca6f482],
        ),
        (
            4,
            &[
                0xc0100cf7258d2b7d,
                0x3fee6c0985910b50,
                0xbffd214214c4cb30,
                0x400b8b99e6b673ec,
                0x40103979a4958526,
                0x4013cac7d7368ab6,
                0x400bc4fd255d44b8,
                0xbff0c394a8670434,
                0x4011af64a2284cee,
                0x400fe9eb2f6c93fc,
                0xbffbfcd3b1b5a880,
                0x401293362b57e828,
                0x3fbbeac94dbdb840,
                0xc00947b04a35d9a4,
                0x40102006bce86a94,
                0xc00ec97cce70b1e6,
            ],
            &[0x40119e27d945534c, 0x401ecb0da5b44964, 0xbfd20ce632f78fa0, 0xc015de1b5655f634],
            &[0xbff571c9c9c4798a, 0x4005653005e5c704, 0xbfd9a202c6aa5fdb, 0xbff3ba492a03fbb9],
        ),
        (
            4,
            &[
                0xc002f5174549bed4,
                0x3f8a9d546dea7800,
                0x400802d5cd753aec,
                0xc002b725a338b6f4,
                0xc0033c9da0290724,
                0xbfe62b0ad07b3580,
                0xbfe10c8de762f6d0,
                0xc012660b481d4d28,
                0x4008727814a57e98,
                0xbfe53c16512b4298,
                0xc002cfb8e219fa5c,
                0xc013a5416be9b260,
                0xbfd9a8baad7d9590,
                0xc00d81cb89a2e5e4,
                0x400eac091afba098,
                0x40135d2fcfb50cba,
            ],
            &[0x4012a4062325ec90, 0xc019ed84d1734ef0, 0xc0011ea13ffcee50, 0x40154544d42b41b4],
            &[0x3ffc027c149be06d, 0x3ff534d20d0af451, 0x40072d1bbcd2a1d8, 0xbfa50fbf8a0dd561],
        ),
        (
            3,
            &[
                0x3fe3448bff8fe8b0,
                0x400b6088038fbe04,
                0xbfe86382640bdf30,
                0xc012fb18831531f7,
                0xc012ec0107ccca3f,
                0xbfeb0e2b592a5458,
                0x400f2907d00a92fc,
                0x401076f06d7a715a,
                0xbfef38357635e370,
            ],
            &[0xc01c21570a180fbc, 0xc021b9a549facc29, 0x4011140cfdb3b6fa],
            &[0x40102a539f2544ad, 0xc003878355e8d1c6, 0x3ff757baac624050],
        ),
        (
            4,
            &[
                0x4002024d10876e84,
                0x400d25641f030a8c,
                0xc00e7929c6d6225e,
                0xc0087acd410290f8,
                0xc002f9a26e899488,
                0xc010ed322934cad0,
                0x3fa6c089c6acc200,
                0xc0119f7a1a1c7546,
                0x3fff53607a7256ac,
                0x40120355a4273b2a,
                0x40117fffab0ef6a6,
                0x3ff0faf9d77fe9a4,
                0x4010a7f2f8c6cb20,
                0x3ff25d0ce802a47c,
                0x40118cf34d5dbbd6,
                0xc00b596c8f8674d8,
            ],
            &[0xc017e8d76d9707e1, 0x40008b1f6872ed68, 0xbfd6fba71d1fdc00, 0x401ac416aa784302],
            &[0x3ff61fccecc1fc2b, 0xbff7daa74f930ea9, 0x3fe8ec93543b9875, 0x3fccee3b41c9c747],
        ),
        (
            4,
            &[
                0xbffde3ca74dc5ad8,
                0xbff53936878e308a,
                0x4010352870a83a44,
                0x4006e432e1220d70,
                0xc00a210f8d466ea8,
                0xc0106c14e4900f24,
                0x4012ee98799102cc,
                0x3ff6f08ecd0dc248,
                0xbfff98c1fe1d76e0,
                0xbff14be3f1922fe8,
                0xc01269205e70881c,
                0x3fd6c82bb5dac8c0,
                0x3ff24268f52f7214,
                0xbff06414b0f6b844,
                0x4004d0276af3e322,
                0xbff13c00a23697a6,
            ],
            &[0xc020c415245b1341, 0x400f5d976afc1eb8, 0xc00891629c05d0ae, 0x4010e94daf2fcc46],
            &[0xc0147528af29a81b, 0x400388de67e9b24f, 0x3ffb4444cdb4de4e, 0xc01e33124a2037d6],
        ),
    ];
    const MEANS: &[(&[u64], u64)] = &[
        (&[0x403ef5cf1e0bedd2], 0x403ef5cf1e0bedd2),
        (&[0x402354e0a7b843e7, 0x401749f0f0d86e04], 0x401ef9d920247ae9),
        (&[0x404001ebfb948e85, 0x3fc6c29d527957a0, 0x40306e3f65fc61f5, 0x40341af280df90e7, 0x4036828e92b67279], 0x40323f6c5579b103),
        (
            &[
                0x3ff8bd4cec07b984,
                0x4037611840b8037c,
                0x40318723cba37e60,
                0x4040a671ca098ea0,
                0xc00dcb262f67e694,
                0x404309555685f2b3,
                0x40062a2cbba8e462,
            ],
            0x40301fedb4407243,
        ),
        (
            &[
                0x403f99da44735f4a,
                0x4031d444831cb9b6,
                0x40404d987197c220,
                0x4009d5ab96eac100,
                0x4022eef39851d90b,
                0xbff13a8c64693ece,
                0x403e0ad84a36e8e8,
                0x403307507e045106,
            ],
            0x4031d73fdd7750fd,
        ),
        (
            &[
                0x4010e54e8e137248,
                0x400d01f5c63c1810,
                0xbff5b77c5fea2312,
                0x40100614ba300c1a,
                0x4034346672d1a88d,
                0x402d633f83f2860e,
                0x403ab1161847caef,
                0xbff9109a650394e8,
                0x40406371c0b102e0,
            ],
            0x4026f493183880bf,
        ),
        (
            &[
                0x404398ce3a6d5316,
                0x403c4953f911554e,
                0x403c70e6293994e6,
                0x40409e86f69f30f8,
                0xbfe74f2b8828f100,
                0x402f82eefccecd44,
                0xbff6e1afaf7b8650,
                0x403e2baa99e93ad8,
                0x403335754f997953,
                0xbfcab1e8cc3703a0,
                0x402e073b114df584,
                0x403df537a26c6906,
                0x4033d7a985bc43bf,
                0x3fdddcccee824350,
                0x40429445b34d667f,
            ],
            0x40339fddefe89b84,
        ),
        (
            &[
                0xc003b2c0e4bb47de,
                0x40407849ca3bace8,
                0x40436a5a1892ee8d,
                0x403ccc30b926d30c,
                0x4042c8317a3406ba,
                0x4032e4c19d64d6ee,
                0x401372db17628a78,
                0x403040c494c3cea9,
                0x403c377b650736bc,
                0x403d953e8e058d98,
                0x402896eab264d79e,
                0x4042d01d80b5140c,
                0xc00b5d7654a647fe,
                0x40314fc20a6ec21a,
                0xc009cb9ecd6ff5d6,
                0x40263982d18d40d4,
            ],
            0x403312d8b6b31e9a,
        ),
        (
            &[
                0x4043c25eec679ec4,
                0x3fd38b9c1c2c9790,
                0x4043ad3663cae3f3,
                0x4041dd7b67153ae5,
                0x4039f8e9471ffaba,
                0xc003db15f6b87d8d,
                0x403037e00c2089f4,
                0x403a2353554e81be,
                0xbfe6ec9745775b78,
                0x4020d755f9f9c8e4,
                0xbfebc5a534e8d178,
                0x40407a97f61d933f,
                0x404217e5659e1fa5,
                0x4042484ccb2b03bd,
                0x403cc8c1f1f649e6,
                0x4034e6b872210611,
                0xc0019bcf2d43cad9,
            ],
            0x40340bce91c58bf4,
        ),
        (
            &[
                0x4030a9ff0212ddd0,
                0x403d3a70e4294e74,
                0x403d04cf3c170086,
                0xc00e60d35b747bb3,
                0xc01285c7459a2463,
                0xbff08520220285e0,
                0x40424c33fc3fb5f1,
                0x3fbb023ebc3dd080,
                0x40291f8ef1b6716c,
                0x40306a61a4b47b1d,
                0x404162724e67c105,
                0x3ff1a65bcf8b42e8,
                0x401b133307b93614,
                0x403dbc9d64162ca0,
                0xbff21c05d1767d38,
                0x4003212a07b64aa6,
                0xc00ef74af1b9fff2,
                0x40430f8b78606bb1,
                0x401600a7ad959c38,
                0x4031916a06f44050,
                0x40281ff3b6e0c090,
                0x404395b2bd5f1f16,
                0x403b0ad5857e69d4,
                0x40360cc3c978efae,
            ],
            0x402e3365fb27e180,
        ),
        (
            &[
                0x403107465f1933c0,
                0x401c347abcf600e6,
                0x404061d8b04d7708,
                0xbfd73317264662a0,
                0x4036faf8a1b59f3d,
                0x40208dc91495f2f8,
                0x401db9eb81f8c5a8,
                0x402ed61da954d1dc,
                0x400c14e05dd2d560,
                0x4035a1f3df5c935e,
                0xbffd0f558eca9560,
                0xc0109d27b575b520,
                0x3ff5c151f0cb41a0,
                0xbfee7c368571ff50,
                0x404142b0a55eb030,
                0x4031f7bfaee5cd09,
                0x40398b078b77a458,
                0x403e0eae89843cb8,
                0x4003868058e1c498,
                0x4042e7c0ae4e2deb,
                0x40289654cfb15788,
                0x402f6c27e2de710a,
                0x4030f97174ded786,
                0x403a498d0e99c42b,
                0x403d93c108e33d98,
            ],
            0x402e5926079d0c21,
        ),
        (
            &[
                0x400dd683007a5084,
                0x404023081e53f85b,
                0x402c87afc202e1b0,
                0x40192fadbf610f72,
                0x4040f2621a8780c4,
                0x40411ebd471e054a,
                0x4040ce1ef01900e5,
                0x40231cd5380b3cd2,
                0x40420ff0b4ab8e3d,
                0x403dea04b1b4b7e2,
                0x404354200e7914ba,
                0x403cf7ee1a13705a,
                0x4043fecf7fda6dde,
                0x40308365708a6e67,
                0x403cb74a9af1820a,
                0x403e27473f0fe160,
                0x403299485bb72f68,
                0x4031b1d204a1a959,
                0x402a097ccda73cc4,
                0x40410ab3014788a7,
                0x40281157222ad772,
                0x403c981c1e0c8b94,
                0x4034489b297e918d,
                0x403acfaf759490c4,
                0x4021d3957a27b769,
                0xbff733112750aa5a,
                0x4039619806947bed,
                0x3ff86d2e44618140,
                0x40265c46d9b4f6c0,
                0x403e2b83d6ea49c8,
                0xc0065c87f6746f66,
                0x4041ff7efe517429,
                0x40357fb91d415a92,
                0x40343f102bc75f66,
                0x403978315942d9c1,
                0xc0037e6f1e40caf2,
                0xc01004f898bd4ee2,
                0x403b6cf72c082688,
                0x403564b73b2ca638,
                0x4037c690ade42fd4,
                0x4040057b556c098f,
                0x401cc4d7015f6aea,
                0x4001f0dadb5f041a,
                0x40434cf79a46fbf0,
                0xc0023a4dba7e1ed4,
                0x4032345366fea3d5,
                0x4037141279075dda,
                0x4042fd71822f5f9a,
            ],
            0x4034920012f5c419,
        ),
        (
            &[
                0xbff19d0948d2ce4c,
                0x403a9b436e909c9f,
                0xbff74178a9a47022,
                0x402ed7a66f47d7ae,
                0x4036e872a1c5104e,
                0x404099647593a928,
                0xc00705f213c1bca1,
                0x403cae9742be96d8,
                0x3ffb2afb2298d944,
                0x402a6c07299e40c2,
                0x404393c5c58fd7b6,
                0x4040a2cd6dee7d14,
                0xbff8ca37ff4ff7e6,
                0xc0132cea5f88dfda,
                0xc00cac229515eab2,
                0x403e2390b836569c,
                0xc00a317c458f8429,
                0x403e526c8134f7d2,
                0x403f55111e58cdd0,
                0x403fcab91c7eb1e0,
                0x4042933b1a67ac31,
                0x40377e246b993f39,
                0x40400ff5678d9d12,
                0x40336db5f7e3d32e,
                0x4039149d523e6d27,
                0xbffdce7319f1acc8,
                0x4033c7723a9e8110,
                0x4043c83ff19d5cb4,
                0x4028ee85764174a6,
                0x403b2a164ce7064c,
                0x400834504d30d59c,
                0x4030ac81c0e5c07e,
                0x40335e122b71a3d2,
                0x403d9ff69625b7c8,
                0x402305b882a702f4,
                0x40301835e76ab0a0,
                0x400c5c3a0dded3f8,
                0x4034fbc8c3d41695,
                0x4042a53801073bd5,
                0x4028cc765ecc2012,
                0x4038ab70d626a580,
                0x40340d6d9b8873c2,
                0x400e6c7175160640,
                0x403a563018ead86e,
                0x40121b0327af9e5c,
                0x40369fd6ed70b108,
                0x4043ddde5c520ca4,
                0x40219ab3b3bd2116,
                0x403916a45d5c3a90,
                0x40248fdcb09add9e,
                0x4037fde47d4a387c,
                0x400ce0395da3e504,
                0x403187c8ed7cc76a,
                0x403e526de93d6a30,
                0x40125fb784384934,
                0x4025eac80cb5b850,
                0x4014a1977e9e531a,
                0x4000ea9b328354d4,
                0x4039285a00318eec,
                0x4040344f2a7ebab0,
                0x4032b4afbbfef5bb,
                0x402e39e8530a35f2,
                0x40213884ff8ab887,
                0x401713bdf4a8ed6c,
                0x4042b40bd753b26b,
                0x403097e40a2e3615,
                0x4039adea54a1e01d,
                0x401e3b2681823344,
                0x40064d14406b273e,
                0xc01257288b8845c8,
                0x4020a0e03d8cf362,
                0x402bb6723a1c24e4,
                0x403274e0c4d3ef40,
                0x4036c0b786c036e5,
                0x403a1b44e2e017cc,
                0x404138f6b0bf2dce,
                0x403f16a60cd32d3c,
                0x4039eac2079a0e0a,
                0x403f3704ca590d38,
                0x403361e13ee04136,
                0x403045f61521cdfb,
                0x4042178d05f389d9,
                0x40419b417bca1420,
                0x4028bc346d1e40ea,
                0x404103f7494f06cd,
                0x402ca9d77561503e,
                0x403cd402cc7804fc,
                0xc00f4acbe47920b0,
                0x4035c328fab7608f,
                0x4042cd992e0c9d51,
                0x402d7a8cc7c0418e,
                0x4041172cf3ce1b52,
                0x4039a0fd1b110d3c,
                0xc010527f8e080922,
                0xbff8ed08d30de5c6,
                0x4023c11564f287ef,
            ],
            0x4032211aebb18ded,
        ),
        (
            &[
                0x40435b5aef2caff9,
                0x4038907e65ded04d,
                0x4035e613a59bd6f9,
                0x4040d961e37f3a27,
                0x402584bfdc020ab1,
                0x3ff93b6b371589c8,
                0x402e1ed3f81c2bf4,
                0x4041ee52f31783a6,
                0x400394c48b27825c,
                0x40312d32603f110d,
                0x402076f6a15d4541,
                0x4026278fdc69988e,
                0xbfeae6d9e9188190,
                0x4041e9aaa9fd77bb,
                0x401a115e1962eaf0,
                0x403e828ce9e51936,
                0x400646b4e3cff610,
                0x402c60b5cad7cf00,
                0xc00f36903bb50ef7,
                0x40357af0317133ca,
                0x4031f046996f984f,
                0x402cd9638bdb2812,
                0x4010121b19319638,
                0x4037b896c80c306f,
                0xc00b2dee98c15d17,
                0x4042805647dedb10,
                0x4030bb2324fa5118,
                0x40367e8de51c5f2f,
                0x402c324573b48cc4,
                0xc01012836bf4f156,
                0xc00d30c29c62b3d2,
                0x403ba76a0de41e5c,
                0x4030e551cfe18023,
                0x401e045683a137d2,
                0x4033327e60aeb42f,
                0x4041195b4bfbb528,
                0x4031f063664a4a90,
                0x403252f4f88c0e0b,
                0x40354aad12d3d827,
                0x404127db54797f3d,
                0xc00ca4c3582c3230,
                0x4038d90e1d76f2ad,
                0x4034ef9b515b6da6,
                0x403b3b8652cbc9a8,
                0x4003597f210e1c7e,
                0x40402591e4934b8a,
                0x403eb6495452b4dc,
                0x401ded7c5563f234,
                0x4042d4ec3a4b2056,
                0xc00514193c9c7f0e,
                0x40338b05b042a33b,
                0xbff1b9b87f0614a4,
                0x400be0ad89797170,
                0x4037ba63d4a81d19,
                0x403abe74f4343e0e,
                0x403091185cd0e9eb,
                0x40182055d1126704,
                0x403386826e527be5,
                0x402e5c6b5f7cc6ac,
                0x4028862ac3ab371a,
                0x402aee0f822527ea,
                0x402f97c30f54e13e,
                0x402747344e63d1d2,
                0x3fe0436943155e38,
                0x40315c2f63105e3f,
                0x401f19d74fa4416c,
                0x403eaed51edab588,
                0x4042ff886ea1387c,
                0x403c8a49fa9b34d6,
                0x4023aebe5dd59048,
                0x403072b2ee6e4bee,
                0x403c41c61885139a,
                0x40153af9f24d8184,
                0x403ef90775ea9e52,
                0xc008204599cbdcef,
                0x4043460b511edf65,
                0x4034102f8e27c7de,
                0x403dce435e0f75f8,
                0x4036058e60e55dae,
                0x40409ac8d85216f1,
                0x402c149c88f348ec,
                0xbfeceb2fbd2d4050,
                0x4011120b736cb2c0,
                0x403c9273696c3440,
                0x4043a1dd4902c53d,
                0x40150d0a548a8b88,
                0x4030e8523385ffe8,
                0x403e22ee1a43cb58,
                0x402170157939118d,
                0x4016651425cf1c02,
                0x403d638c9c4f81ce,
                0x3fd0221b00e8bde0,
                0x402403dd283f85ff,
                0x4035c1a6821ee67c,
                0x40315af8a604298a,
                0x4042d9451c5ff38b,
                0x4030c46cd896c2ce,
                0x402ad2e0e174f11a,
                0x400b730a4f57a6e0,
                0x403fbcafd8339f2e,
                0xc0060ac7ce59686c,
                0xc0111ec27c99a9e9,
                0x4026e45be21472b6,
                0x403f37282882a894,
                0x4019d8b6e59a20b0,
                0x40300efe335c5d52,
                0xbfeceba322b04970,
                0x401e5d228c039028,
                0x4042a3f15719c51e,
                0x4040d77d3e1879a2,
                0xbfe5fefdb620fc70,
                0x4042fed586bbea93,
                0x40301577a1b4f00b,
                0x3ff19f31f34df0b0,
                0x40270f5de031551a,
                0x404323568795c85e,
                0x4009fef9d8b8d6d8,
                0x403d4bdc726ac69c,
                0x404290184502cdb5,
                0x404217f5a241e8b6,
                0x403cff732ecae46a,
                0x404246b0313a5155,
                0x3fc47512d9eb1d20,
                0x403a466857b26faa,
                0x404327ab3c8b4b54,
                0x4032797e3b92e5e7,
                0xc0113df1c06f3818,
            ],
            0x40315893387896c4,
        ),
        (
            &[
                0x40201aaeb9c7f4fc,
                0x402dc79231c1dd62,
                0x402b24aa255a026e,
                0x403b970eec29914e,
                0x40068f75d9395fba,
                0xc012ce3afa7f5450,
                0x40389dcb8952c4ad,
                0x4043b95a509cc11f,
                0x4030c1a0aad50e4c,
                0x4039a358d70c67be,
                0x403af3f845697329,
                0x4039336024eea38c,
                0x403ebd5df3d99a02,
                0xc00d21a5b66519a5,
                0x403aa5a00bb53f5f,
                0x402d364eadba599c,
                0x4028c5099fe068e0,
                0x403f22074779f64e,
                0x3fea78cd4238c0f0,
                0x404234f8564ec448,
                0x403f8a2a855a008a,
                0x404045169f94976a,
                0x40422e202bee7ed2,
                0x40134a168646ae2a,
                0x4035b79da37dd96d,
                0x4041da386221c7d5,
                0x403374d506a7ced3,
                0x4039aa597637bf5f,
                0xbfd2cea2d9ed0c40,
                0x40390aa5ac7c48c9,
                0xc00eb48137bb6698,
                0x403211b211c9cd15,
                0xc00e1e58d7d01b80,
                0x4021b8ea1c7b8478,
                0xbfb0071e18e5fb40,
                0x401d82f9f60074f4,
                0x3fe9ac871f360ff8,
                0x4039b001ee477d2f,
                0x4032b86fc49976e4,
                0x403dd3b62329780a,
                0x403f7d0a97fbe2ea,
                0x403aefcb3f4576ff,
                0x403627cfed612d4e,
                0x40327d4961257ff8,
                0x403dab6aaee42f68,
                0x402cdbd263fc620e,
                0x40283bbcf47efc94,
                0x4029c4ceb9453fc8,
                0xc00f0754fe02a5ac,
                0x4011a11ed756062e,
                0x4036fdaa8be8e2bf,
                0x4029567652631e2a,
                0x402c67b1c4fdcf24,
                0xbfe65e7661142760,
                0x3ffe7f5285267228,
                0x40412f0163267100,
                0x403f0440ffa15c64,
                0x40263a045ccc4214,
                0x4042192b1f0b3f4b,
                0x4034b7e6f76a58eb,
                0x403cb0dc92825ea0,
                0x3ffe5556c6e65714,
                0x4043071914795dcc,
                0x402ec5d4849915ae,
                0x3ff34cc4ccd5d890,
                0xbfffeaf55c0eaca2,
                0xc0013c50e0c60408,
                0xc013d0ff7926650b,
                0x403df4e2bac38c6a,
                0x403ebfc4a4701a7c,
                0x401c443ae0d75a44,
                0x40208d5f32e39e4c,
                0x404207c7f1d9d947,
                0x4015d009ee8c9780,
                0x4041c3a00fd7669f,
                0x4040079468fb9ead,
                0x402ad7761e9700de,
                0x402f215c95d28706,
                0x402a5fbacf1d71ca,
                0x40266aa5f2e24246,
                0x403aabd2a117d9c8,
                0x40398992e8da490e,
                0x4043da708877f8f6,
                0x3fd9f90b03279820,
                0x4021cbb7dd64765e,
                0x4032cd7865b96ad5,
                0x403e997b426bd8ea,
                0x4043d5503308aa4b,
                0x403fe9928444601a,
                0xbfe83596e4deb860,
                0x403d53547832c0d4,
                0x4013346f31527206,
                0x402ccdd3b39170c0,
                0xbffa51871950500c,
                0xc00e252b343a35d2,
                0x402c9b44669093e6,
                0x404142020647b626,
                0x40201b5363d9487c,
                0xc00da8b409492684,
                0x403a11f1414f1481,
                0x401e4290990f9634,
                0xbff25a9a3c00f81c,
                0x40107fd8ea8b14a8,
                0x40415cb01d421c16,
                0x4041c39a851de9c0,
                0x40316300b9922486,
                0x40306ac9552f2a41,
                0x403a173c82ca0f15,
                0x4024e1ee313efff0,
                0x4028ab8465045ff0,
                0x403e1e337d689aba,
                0x403900da723887d7,
                0x4041796b62a67cbf,
                0x4034a7e0912852e0,
                0x404017ac1c7fbc95,
                0x404049af5b8f3e21,
                0x4016a8eadf942190,
                0x4037d48a7da0278b,
                0x4034021331d8be4e,
                0x4001d0de9a21fbf8,
                0x40138ed7e2cb76f4,
                0x402938f41f1d6da0,
                0x4042cd0607fd9e59,
                0xc00bc4e0539529f6,
                0x40432edffb5bb2c4,
                0x4042deceb734677f,
                0x402a447f8cb507f8,
                0x40371ced546771d8,
            ],
            0x4031bcf75a3469ec,
        ),
        (
            &[
                0x4021448975ad95f0,
                0xc008b9c662013803,
                0xc0105f1a330b67fe,
                0x403be054d646f422,
                0x40153b31021ba372,
                0x4031e511d515ca73,
                0x401f870e786780c6,
                0xc0123fef276343aa,
                0x40294fcd5a291c98,
                0x402f6c95856b710e,
                0x4043253312786f26,
                0x40322991fa6cd381,
                0x4043596dc31a9bde,
                0x402a13c8970be25e,
                0x404079f44d0d60f9,
                0x40324631f96f0585,
                0xc00fcac53811db4f,
                0x40423440411d08a4,
                0x4039ed6bce816dfc,
                0x4034fb80ea0199e1,
                0x402d4b5d6e245eac,
                0xc0127b2760846a80,
                0x404124f39cadb5dd,
                0xc0045e31c2798ed0,
                0xbfc3aa4e8cfb3080,
                0x403ded2ec949a810,
                0x40208345fc86a0bb,
                0x40246dc8fd97ca4a,
                0x401d2835506f8298,
                0x4030034de094de71,
                0x403e7f010120256c,
                0x4023ee8bb2ad9e7b,
                0x3fec02dc77d2fd00,
                0x4033c9549a541c5b,
                0x4025cac367d1e86a,
                0x4041a20973c743a2,
                0xc00186bc8fdc605d,
                0x402bad3c3d7fccc4,
                0x402c13a68d470d0c,
                0x403f6a8f13248b20,
                0x400b77aef1d048dc,
                0x403e92a1f0aa3e58,
                0x4033cfe7b3cd2ebc,
                0x40402b3803b6537b,
                0x403f4bf213b4b116,
                0x40319e29dd157988,
                0x403b74dd1b208a14,
                0x3ff13d60ceda1bf0,
                0x403cf08b5ab3f2a0,
                0x40122d0d2ccc3cbe,
                0x403428f2324f1113,
                0x4003ca680fd2f768,
                0x4042d1eefb8a6c99,
                0x402a1df003dd3dfe,
                0x403886c2c8bfa023,
                0x4031d69647985333,
                0x403a0727167578a5,
                0x400e095379b9ef58,
                0x403dc90cbb73f93c,
                0x40290248b03adda4,
                0x4037e3130f0ae2b0,
                0x40427b22d05324bd,
                0x4038955f007a578f,
                0x403cfea6b6c225ee,
                0x40310477da086e1a,
                0x40304028f3893311,
                0x40420aa2b331c159,
                0x4030351904bf06ff,
                0xc00a20457f6bd022,
                0x40221889ec8d34b8,
                0x4030720590a9fb39,
                0xc0110430892d52ab,
                0xbfe2b04206fb04b0,
                0x4034a0c5d362736c,
                0x4006678ce2792fe8,
                0x4042b1fef226f432,
                0x3fdb954a0b6f5da0,
                0x4021953a9b956828,
                0xbfe942daf6b44ca0,
                0x402870ad371da680,
                0xc0124cfd151207a5,
                0x40368dea26080159,
                0x3ff386792a41c7bc,
                0xbf96cf2337a43100,
                0x4025c1250469614a,
                0x3fbf1254511cb040,
                0x4019524ce9f3268c,
                0x4042abb57cd68533,
                0x4022a658ab7b2a7c,
                0x403a7b1ceea5f0bf,
                0x40389025caf1f146,
                0x40394957cce9cf3a,
                0x402ee2dd16fe78fc,
                0x402daa18d1245102,
                0x403839a60583b2d8,
                0x3ff7d6924d664500,
                0xc007d643528517d2,
                0xbfcf71c7ba6701a0,
                0xc00e9954fda278b7,
                0x402fd0e6d79ebb1a,
                0xbfecb2aa6a330110,
                0x402ea6030eebb14a,
                0x4034bdce634c774b,
                0x401743e997361428,
                0x403960d2ce79b8f3,
                0x4031f12c682f945e,
                0x40228868777693e2,
                0x4032aa0dce0014df,
                0xc00bef633d75deb3,
                0x4033a1ad519a0c68,
                0x4005c8836f4e229a,
                0x4042d3def36fd33e,
                0x4033f14010ef1f46,
                0x4032bf2e58cada15,
                0x4012aafee1c379cc,
                0xbff5fa1a4790551e,
                0x4000d367773ea54c,
                0x40257650727d69e1,
                0x4006f50511bcfd18,
                0x40417375ddc1faed,
                0x4020d65a045c2883,
                0x402c2bd6c868500c,
                0x4028789d92e4582c,
                0x402721f10b647cde,
                0x4008414f339cd67c,
                0x4039bdf012bd5bc4,
                0x40404457a0f7bd98,
                0x4034884b91e126bb,
                0x4015be95ed7ecd3c,
            ],
            0x402d839f3e55037c,
        ),
        (
            &[
                0x403d9cff2a4a608e,
                0xc00b9c10dadcec61,
                0x403a033830fab8df,
                0x402d49ec021d3d54,
                0x400ceb92078cfed4,
                0x404383cdf9fd8f11,
                0xbffb3f80da97b14a,
                0x4022d7d1ffbd49d5,
                0x4038b49e6bb04973,
                0xc008024fcf1020a4,
                0x403d4f36358ae68a,
                0xc013cb0c18f7e250,
                0x40077a6dd2aca578,
                0x404133c87b4f16c0,
                0xc008b489b08c1a82,
                0x40410d96038f2e7c,
                0x400231acaa0a1bfc,
                0x40286e346f336ef4,
                0x4020edf70abd1f1e,
                0x4038531ed817d4a7,
                0x403773b853113ba2,
                0x40053c7470a98cd0,
                0x401b1ec3c249fbc6,
                0x403104f0987ff1f0,
                0x404205d7c15958f2,
                0x40308c6de2cf561d,
                0x40383f8d7c86696d,
                0x403f477d3d56427e,
                0x40397d994e76b652,
                0x4040a45132f0037f,
                0x4028434c08c7f01e,
                0x403bdc6e8c7821a6,
                0xbfe19c91bbfcf780,
                0x40110213fcdf1b22,
                0xc0016d6b060fa1f4,
                0x4040b8c650cbf985,
                0x40068ebeb9ba209c,
                0x4030377b3d32e733,
                0x4023bf4bfed36fe5,
                0x401e65c03eac3298,
                0x3fef47f82f210d58,
                0x402d6c350e7d3daa,
                0x4031336356b21a2a,
                0x4032cc6c8bfb0e6a,
                0x40397d8180847428,
                0x4041378913c0b2d8,
                0x4033193cbc53989e,
                0x4033a7e6a36e7178,
                0x4007e52262a7c6fa,
                0x4027e2f7c667b2ee,
                0x40219fdcaa6df92d,
                0x403ab0d503a42ba7,
                0x3fe55d7cd77aa170,
                0x40304cd53b5169df,
                0x401598d3524544b4,
                0x40419408a9d448a8,
                0x4006dcf018dfbce0,
                0x4034da1750133555,
                0x40228c827cd6ec68,
                0x4035eb4dbb5b0b1d,
                0xc00fb812939cbcf2,
                0x403df93c79c5ca20,
                0x401fb89e26c32d56,
                0x4029af3d505e4b48,
                0x4035bfc0bac38204,
                0x40427002fcf40e13,
                0x403455285433c4e5,
                0x40329440a239f04e,
                0xbff0e84ebf0a59fc,
                0x40030ee33cac2c50,
                0x400870dcdd32b3b0,
                0x4040c12fc66cb7db,
                0xc0108b63a0351305,
                0x403f8abc9d1259da,
                0x4024041e5c574f78,
                0x403d9c63571325a4,
                0x403001b8ee0a21b7,
                0x4042163a23b1d93b,
                0x4028e8eeaeb8fe3a,
                0x400322b5f8e3c246,
                0x4026ddb5bf234e80,
                0x4035b9bd50b6c932,
                0x3ffa136eb4bc4f98,
                0x4037d7773e68cdf2,
                0x404064cd4fd08976,
                0xc013080636e5e8ad,
                0x40438934ce7733fd,
                0x402449cfe26627a6,
                0x403516e172e722e3,
                0x40425813311ee1aa,
                0x40373770426c2f48,
                0x4042af10960b5fe7,
                0x403c38a15c8234ac,
                0x40418ee477723528,
                0x403dab5bdd13fb0e,
                0x4031e96619a4c586,
                0x4016417c0cacac5a,
                0x4037ae28dbc78c54,
                0x404048bc296117ff,
                0xc0040a6801f4f9f4,
                0x403f40c7cf0497ee,
                0x402b443ef708cb02,
                0x40118024bd88cf80,
                0xbfe0b69bf9d17a80,
                0x403cd4d4611b1e52,
                0x402c8632cbf00d1c,
                0xc00a64bcc3ac2e68,
                0x4016983c38b906bc,
                0xc0071177f139a28d,
                0x401e851d803ecca6,
                0x4001fac9f589a2c4,
                0x402b8790cf9fac8e,
                0xbff68a9ecc6b7034,
                0xc01242c7f2e1e68e,
                0x403947fbec69d12b,
                0x4042b0924d57124f,
                0x403b7a8130f595b4,
                0x3fe04a9b3a8dc3c0,
                0x404324c8afaedfaf,
                0x404052a0e750eedc,
                0x4042d251c53fc8ec,
                0x4028aa586ca579a0,
                0x4032863f638bf12a,
                0x403644ca7e6c98ae,
                0x4043e1230af6d45c,
                0x4042bf800e1c84c9,
                0x4023369b8bc0ab99,
                0xc00fb7e22d5c54fd,
                0x4035a66e257cc7f3,
                0x403cdb43a5a2bb88,
                0xbffcabff8e47c0e2,
                0x404186f7b5ed8ca2,
                0xbff3df90068fd074,
                0x403a001ee0ba93a8,
                0x403e4faad868eb6c,
                0x404362b3394d0c42,
                0x401ea23e0fed3ff0,
                0x40319239726c4c6d,
                0xbfcc6f3b95f61b80,
                0x403aa490ce93ca5e,
                0x40432c2c9b2a46b7,
                0x40427dcc634a1f64,
                0xc01160e8da8c3a4b,
                0x3fe289081d62fe98,
                0x4043dd5e468bc06f,
                0x404279529e16b4de,
                0x403c48ea83b0c826,
                0x403d808c64243d3a,
                0x402c4b4930f06bda,
                0x40374117a84630d5,
                0x4041e136b743005e,
                0x402e41c663aa6f9c,
                0x4028f1690b15ca42,
                0x401ee3897b7e9096,
                0x402ed722d9499e44,
                0x40356079fe6db7e7,
                0x4014c6f000f85b5a,
                0x3ff798273d56b454,
                0x40143140c7247b44,
                0x3fe06ee090351180,
                0x3ffa5f1b9e2718c4,
                0x402c3689c40950c4,
                0x403d556e01b884d0,
                0x40299a009be74578,
                0x403977044f4ed8a2,
                0x4031767f31432f12,
                0x403329dca389342f,
                0x40425913e2eb78db,
                0x3ffc30a8ae32dc1c,
                0x4038655c5c09ebbc,
                0x4020a41145c5ae06,
                0x4022489b933224b0,
                0x4036f2061cbec682,
                0x4043cbd74a1adc2d,
                0xc00d9c56ae6567ab,
                0x402105ae6621194b,
                0x4041f348e9bfbb26,
                0x400a7a89f0913240,
                0x402f1e006f44da12,
                0x40165537d8c80bea,
                0x3ff1289316cea398,
                0x403a9b989de8dd94,
                0x40413d1be8206914,
                0x40380cb155c07449,
                0x403b0715184d357e,
                0x402026320218dfb2,
                0x4040be518fe667a3,
                0x40248cad1f2be666,
                0x4014853602d5a184,
                0x403627815c07254d,
                0x400a3dbd81ff2b44,
                0x404033b98a97641c,
                0x4029ff854f628d5a,
                0x404121f8980195f4,
                0x4037cdfbdc2c007a,
                0x40435792d8170dde,
                0x4004f7de1b5b6722,
                0x4018e0f63fecc300,
                0x40363bb7655c1a5c,
                0x40176811f3ef853c,
            ],
            0x403101102440c238,
        ),
        (
            &[
                0x40344206373104c8,
                0x40199e5607159cd0,
                0x40392ffbfd9bfa57,
                0x403eb29051b0294c,
                0x4042013382e1e45e,
                0x403b41643963f40c,
                0x400d6d354ed2a830,
                0x40194bc0ca79ebb0,
                0x404210f5f0c08a48,
                0x403827caee27c534,
                0x3fb9c7e712bac480,
                0x403907bb9b7bb1f8,
                0x40203ccec6a572a4,
                0x403cf55efbcedcb0,
                0xbffce1825da9e184,
                0x404052023b04ae9b,
                0x4020a50a2bf4c106,
                0x404393f30196b80d,
                0x4042ebae89b6f7be,
                0x401acaf855e1578c,
                0x403fe813673a8048,
                0x402a50626329ba8e,
                0x40430072bf87d5a9,
                0x402c7bb22b5c1456,
                0x4038c81e515cd7bc,
                0x40426c3bc064ccf7,
                0xc0087d7d04c1f9e4,
                0x4031e12e19e8fb0b,
                0x4042d7447de0d98d,
                0x40430c23b13ad5b0,
                0x404221f1d635e8e6,
                0x40365438580d1c1f,
                0x403c89c67a3f4a24,
                0x4040edb22da112e6,
                0x402fef4a24f5eb22,
                0xc00cefac22957b0f,
                0x403deaa403a075ec,
                0x40409221b1e1bca1,
                0x40303e304e2f7edc,
                0x4037821048d8f2e1,
                0xc0079beaafe7acc2,
                0x40426882d4060311,
                0x40308798efaaf3ca,
                0x4004dc2df7b0b99a,
                0x402113f2d4fffcac,
                0x401a7dc6324795d6,
                0x4027dbb0715909b0,
                0x402d7907574d3146,
                0x403a632d64cf57b7,
                0x403ff6e4b6932af2,
                0xbfe9f7fc8cadfe88,
                0x4034da62b6efc9fd,
                0x403d4c90eda98148,
                0x402460395e25cf74,
                0x402467deb145eeff,
                0xbff6b2762a59be64,
                0x4031d122d4d96899,
                0x3feab9957ee67ff0,
                0x403841629b10b1a6,
                0xc01005bb578874f4,
                0x4042c71dd64b036e,
                0x40384ef2c6a36c4a,
                0x4008bf343afdd770,
                0x4032cd5836fa436c,
                0x401bcb3e63240258,
                0x402dd502f16eb48c,
                0x404025789e649a56,
                0x40402a2c2b38b235,
                0x4036160f800b70bd,
                0x403ae730466fa321,
                0x403539df2f0c8564,
                0xc00987e65937c8b8,
                0x4043323af3dba5a3,
                0x3fe6e0fb7803ed10,
                0x403d2f2c855b4dc4,
                0x4031a6803528cc98,
                0x4040e06a55b88daa,
                0x401697937e92109e,
                0x403cb2fe1a35e51c,
                0x40418eb0cd6aef29,
                0x401cb1f2befdf2c6,
                0x401eed59dfff0582,
                0x4040832197d7159b,
                0x402ef2a0a65af50c,
                0x402a1c9a9c149b2a,
                0x4034e10653c517c8,
                0x403c5150c9680d3e,
                0xc012581b631492f3,
                0x4043a34e8b87dcf8,
                0x402f077fb7e3b490,
                0xc013cd1bb3c65bf6,
                0x403553ee0ffdcabc,
                0x402ce8d09afbf7c2,
                0x4026c64e3aeede40,
                0x40347c78cd2d4371,
                0xbff137f83891d4d2,
                0x403850f77057dbfa,
                0x4022a45350503812,
                0x403ab994b6ebd668,
                0x401dd1bf82f02d4c,
                0x4022a996cd3f62e3,
                0x4043de1ba5e7fb6b,
                0x4040063377d23650,
                0x403704c8bc987d3c,
                0x4025b9a76b9bd4ba,
                0x3ff4aa47c21f3ca8,
                0x4035cd02fc581096,
                0x402d33e5ce6bc340,
                0x403f69c11b98bebc,
                0xc01375d78c341fae,
                0x4035202cf82bf36f,
                0xc00c7736a78e23bd,
                0x4031d4611c638395,
                0x402a0d0af2da5a02,
                0x40283abc2fd497d0,
                0xc0026f82c885be53,
                0x40201ee664b9ec62,
                0x3fdab9cc65d18e70,
                0x4019fc9d29e135d8,
                0x403d1dda4ea8837e,
                0x401b832e8be4c2fe,
                0x404083b0f90af6fd,
                0x4027a88b0e74d402,
                0x4043d9e248b1ecb1,
                0x3fdbacea932f9ab0,
                0x4033bbb8a28cbd38,
                0x3fe3438afb461808,
                0x403a8fc86a246d00,
                0x4002fb3f8b3837d2,
                0x40275af0bbdc63ae,
                0x404139c5299a9bf5,
                0x401997bc815dae92,
                0x402a301e3d0b1032,
                0x3fdac4c5df9bf0a0,
                0x403b0ddba4e6ae80,
                0x40338a4b6637a5d3,
                0x402654c6e651f11e,
                0x40387a4360a21a44,
                0x40370a3947d98971,
                0x4041301f3bd17de9,
                0x40425d6a5a0ba5df,
                0x40374529c6dc21b2,
                0x4037953d1ef11180,
                0x3fe239472e4c9940,
                0xc013d3ddc4ecd819,
                0x3ffb669ba6c75a08,
                0x40341c2ade3e186a,
                0x40402031eebb3cb3,
                0x4039d636ea2303a5,
                0x4026687de8a0c41a,
                0x401d9241e43867a4,
                0x404202e817d3a9ad,
                0xc00bd64e2d1afb30,
                0x40430b15c79fce43,
                0x403e62f3cac3ca74,
                0x4004d015bbbffb88,
                0x4040135d2866efdb,
                0x403709cdc096b445,
                0x402e377181d6cc5c,
                0x3fe629ef98b7dfa8,
                0x404377f2e2ea33de,
                0x402f290748a2a890,
                0x403dd0b6bdcedd70,
                0xbff0fe276355ce40,
                0x4033e91c1c11bdde,
                0xbfcf7b887d9d7aa0,
                0x3ff5638b04eef9f8,
                0x403bcd15edcae1f6,
                0x40355d59ff1327d3,
                0x403173eb90ae3b20,
                0xc00de452609a4f98,
                0x404011dfafc1d5b3,
                0x403af3f4347042ae,
                0xc011ee689d4c4765,
                0x40270c66dad6b19e,
                0x4035de9098752cca,
                0x402205515669ad52,
                0x402bc0d1a65ef518,
                0x3fffe8d4f235d790,
                0x403d960143f23d5c,
                0x401ddf3f93fd009e,
                0x4041b904aad63c65,
                0x402b2337aeebb972,
                0x4042ac4edbfd070f,
                0xbffe0734c723475c,
                0x40147981b0be1e96,
                0x403d6b1e4bdd1798,
                0x401129f4a20aa136,
                0xbfb7375fdcaf6800,
                0x40286e0888c81dde,
                0x403e3d73266090ae,
                0x403aa9af6115ebf2,
                0x403b0eabeea99144,
                0x4031b091980b96e9,
                0x403179c31f522078,
                0x4020b545126453fe,
                0x402bae4574ada16e,
                0x401e5484aa1d3284,
                0x4035aa7a5f142b9a,
                0x40423a67e0119e33,
                0x403936e5491fd5ae,
                0x4041f11fde4db0b5,
                0x40180fd15929e42c,
                0x4032961805af1f0b,
                0x40265199a4fe128a,
                0x40413d031920b295,
                0x401aeff983edcbac,
                0x40322762d22afb61,
                0x4000ced87aa3b1e6,
                0xc012e0731b8ba867,
                0x4041d089f1877e0a,
                0x4022d463c70ac6db,
                0x401e0ae0e692a7b2,
                0x40416ca5c4f4444f,
                0xbfcdcebc0094bba0,
                0x4008f39259df6d9c,
                0xc001eac88c444ca4,
                0x4036d720a13e5548,
                0x401b2e657db4d534,
                0x400e34c8345f0c90,
                0x4043fca60030d3aa,
                0x403fee822d85e7a0,
                0x402d67cd47f3d360,
                0x4037e0e6c49abf2c,
                0x40006fa7efdc0ae4,
                0x403aa3e0ac0da787,
                0x403cc9fc2f690ce6,
                0x402be59f6056ccee,
                0x40398d7b68b7b27a,
                0x40235788df511042,
                0xbff2e1b199660af2,
                0x40194012e73ff44e,
                0x40085edf2ed01fe0,
                0x403746d4e8ccaea0,
                0x40259fef21332934,
                0x403d3107ff546c68,
                0x403471209cff72d0,
                0x4035793e12ad2fa6,
                0x3ff8b9adf229fb80,
                0x403400ba090db6c4,
                0x4028dfad43dd1934,
                0x403665782cc56d2e,
                0x404360cca71f67be,
                0x403b0f0b708c6d94,
                0x40401097af824e7a,
                0x403852a90cf25422,
                0x401de7e537d166c4,
                0xbffa0ca79f257684,
                0x40352b49eac40652,
                0xbfbb388d75dce200,
                0xc011df00f67c21b4,
                0xbfea7c0c06fb3848,
                0x4043dc82387992d5,
                0x403b54a1c102da3e,
                0x402e456dbd4d7a5a,
                0x4029e7cc3342ad28,
                0x400636f91f3026d4,
                0x4032b0fe5b36131c,
                0x4034308f1ba79261,
                0xc007396ddff1db88,
                0xbff4ab557dea99a2,
                0x401a379a0089f218,
                0x402bf2700244aee8,
                0x4041397125298f0d,
                0x4043725c1f9cf31f,
                0xc00558451f33dc9c,
                0x404033ff364a4ea6,
                0x4015afd86cc029b6,
                0x4032d9206e1d6084,
                0x403ee9c05ffd7694,
                0x402c4e5fa984d032,
                0x403b77d9d43633a0,
                0x403ce24ce5408d4c,
                0x402133c05195d948,
                0x40185ce111b1b95c,
                0x404379f20a1ec185,
                0x403961cec423e2fd,
                0x401500f8c740ca0c,
                0xbffbcbc884285a8a,
                0x402e47e77054de70,
                0x403770e4872dc3c6,
                0x40402137fe2421cf,
                0xbfe5af34ec16aab0,
                0x4040bd66b699298b,
                0x401058c0bb415dd8,
                0x40347634cd2bd62a,
                0x4043a734cd2eb11b,
                0x402fb9c50f27338e,
                0x40257e0e4c8b732e,
                0x403594a5097634bb,
                0xbff513c0f8a8833a,
                0xbfc2c81105fc74a0,
                0x403cd006289fef5a,
                0x40225c9a20634747,
                0x40336555a838b755,
                0x401f38c5ab81c17c,
                0x4039e10cf616b35a,
                0xc001ba7105a7daa3,
                0xbfffabf07000c4de,
                0x401b294067b835ac,
            ],
            0x4030fdcbeed0ec5a,
        ),
    ];

    fn f(bits: &[u64]) -> Vec<f64> {
        bits.iter().map(|b| f64::from_bits(*b)).collect()
    }

    #[test]
    fn expm_bitgleich_zu_scipy() {
        for (i, (n, a, want)) in EXPM.iter().enumerate() {
            let got = expm(&f(a), *n).unwrap();
            let want = f(want);
            assert_eq!(
                got.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                want.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                "Fall {i}"
            );
        }
    }

    #[test]
    fn solve_bitgleich_zu_numpy() {
        for (i, (n, a, b, want)) in SOLVE.iter().enumerate() {
            let got = solve(&f(a), &f(b), *n).unwrap();
            assert_eq!(
                got.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                f(want).iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                "Fall {i}"
            );
        }
    }

    #[test]
    fn mittelwert_bitgleich_zu_numpy() {
        for (a, want) in MEANS {
            assert_eq!(np_mean(&f(a)).to_bits(), *want, "Länge {}", a.len());
        }
    }

    #[test]
    fn expm_diagonal_und_null() {
        let z = expm(&[0.0; 16], 4).unwrap();
        for i in 0..4 {
            for j in 0..4 {
                assert_eq!(z[i * 4 + j], if i == j { 1.0 } else { 0.0 });
            }
        }
    }
}
