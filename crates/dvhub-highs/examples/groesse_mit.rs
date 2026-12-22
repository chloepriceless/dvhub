//! Größenprobe: kleinstes Programm, das HiGHS wirklich einbindet (Release-Profil des Arbeitsbereichs).
fn main() {
    let inf = f64::INFINITY;
    let lp = dvhub_highs::Lp {
        cost: &[-1.0, -2.0],
        col_lower: &[0.0, 0.0],
        col_upper: &[3.0, 3.0],
        row_lower: &[-inf, -2.0],
        row_upper: &[4.0, inf],
        start: &[0, 2, 4],
        index: &[0, 1, 0, 1],
        value: &[1.0, 1.0, 1.0, -1.0],
    };
    let s = dvhub_highs::solve(&lp, None);
    println!("{:?}", s.map(|s| s.x));
}
