//! Bitgleichheit gegen scipy 1.17.1 (`linprog(method="highs")`): die LPs, die `heatplan.py` bei den Wärmefällen der
//! Fixtures an scipy übergibt (aufgenommen mit OHMRAKEL fab6332f im Python-Image, Gleitkommazahlen als u64-Bits),
//! müssen hier mit derselben HiGHS-Fassung bitgleich dieselbe Lösung x ergeben.
use dvhub_highs::{Lp, MODEL_STATUS_OPTIMAL, solve};
use serde::Deserialize;
use std::io::Read;

#[derive(Deserialize)]
struct Sparse {
    shape: [usize; 2],
    indptr: Vec<i32>,
    indices: Vec<i32>,
    data: Vec<u64>,
}

#[derive(Deserialize)]
struct Call {
    case: String,
    c: Vec<u64>,
    b_ub: Vec<u64>,
    b_eq: Vec<u64>,
    bounds: Vec<u64>,
    ub: Sparse,
    eq: Sparse,
    status: i32,
    x: Option<Vec<u64>>,
}

fn f(v: &[u64]) -> Vec<f64> {
    v.iter().map(|b| f64::from_bits(*b)).collect()
}

/// Wie scipy: Zeilen = A_ub dann A_eq untereinander (CSC), lhs = -inf bzw. b_eq, rhs = b.
fn stack(ub: &Sparse, eq: &Sparse) -> (Vec<i32>, Vec<i32>, Vec<f64>) {
    let cols = ub.shape[1];
    let rows_ub = ub.shape[0] as i32;
    let (mut start, mut index, mut value) = (vec![0i32], Vec::new(), Vec::new());
    for col in 0..cols {
        for k in ub.indptr[col] as usize..ub.indptr[col + 1] as usize {
            index.push(ub.indices[k]);
            value.push(f64::from_bits(ub.data[k]));
        }
        for k in eq.indptr[col] as usize..eq.indptr[col + 1] as usize {
            index.push(eq.indices[k] + rows_ub);
            value.push(f64::from_bits(eq.data[k]));
        }
        start.push(index.len() as i32);
    }
    (start, index, value)
}

#[test]
fn lp_der_waermefaelle_bitgleich_zu_scipy() {
    let raw = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/lp-heat.json.gz")).expect("Fixture");
    let mut text = String::new();
    flate2::read::GzDecoder::new(&raw[..]).read_to_string(&mut text).expect("gunzip");
    let calls: Vec<Call> = serde_json::from_str(&text).expect("json");
    let (mut gleich, mut abweichend) = (0, 0);
    for (n, call) in calls.iter().enumerate() {
        let cost = f(&call.c);
        let cols = cost.len();
        let bounds = f(&call.bounds); // (cols, 2) zeilenweise
        let lower: Vec<f64> = (0..cols).map(|i| bounds[2 * i]).collect();
        let upper: Vec<f64> = (0..cols).map(|i| bounds[2 * i + 1]).collect();
        let (b_ub, b_eq) = (f(&call.b_ub), f(&call.b_eq));
        let mut row_lower = vec![f64::NEG_INFINITY; b_ub.len()];
        row_lower.extend(&b_eq);
        let mut row_upper = b_ub.clone();
        row_upper.extend(&b_eq);
        assert_eq!(call.ub.shape[1], cols);
        assert_eq!(call.eq.shape[1], cols);
        let (start, index, value) = stack(&call.ub, &call.eq);
        let lp = Lp {
            cost: &cost,
            col_lower: &lower,
            col_upper: &upper,
            row_lower: &row_lower,
            row_upper: &row_upper,
            start: &start,
            index: &index,
            value: &value,
        };
        let sol = solve(&lp, None).expect("solve");
        let ok = call.status == 0 && sol.model_status == MODEL_STATUS_OPTIMAL;
        // Bitgleich nur auf aarch64 (dort aufgenommen). armv7 und x86_64 runden anders (x86_64: alle LPs bitweise anders,
        // Zielwert gleich; GitHub-CI 18.12.): dort zählt der Zielwert (Christin 09.12.: „gleiche Qualität reicht“).
        let zielwert = |x: &mut dyn Iterator<Item = f64>| cost.iter().zip(x).map(|(c, x)| c * x).sum::<f64>();
        let gleichwertig = cfg!(not(target_arch = "aarch64"))
            && ok
            && call.x.as_ref().is_some_and(|x| {
                x.len() == sol.x.len()
                    && (zielwert(&mut x.iter().map(|a| f64::from_bits(*a))) - zielwert(&mut sol.x.iter().copied())).abs() <= 1e-6
            });
        let same = gleichwertig
            || ok && call.x.as_ref().is_some_and(|x| x.iter().zip(&sol.x).all(|(a, b)| *a == b.to_bits()) && x.len() == sol.x.len());
        if same {
            gleich += 1;
        } else {
            abweichend += 1;
            if abweichend <= 5 {
                let maxd = call.x.as_ref().map(|x| x.iter().zip(&sol.x).map(|(a, b)| (f64::from_bits(*a) - b).abs()).fold(0.0, f64::max));
                eprintln!("ABWEICHUNG #{n} {} status {} modell {} maxdiff {:?}", call.case, call.status, sol.model_status, maxd);
            }
        }
    }
    eprintln!("HIGHS-SCIPY gleich={gleich} abweichend={abweichend}");
    assert_eq!(abweichend, 0);
    assert_eq!(gleich, calls.len());
}
