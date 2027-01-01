//! Tests mit echter Datenbank zählen ohne `DVHUB_TEST_PG` als ausgelassen statt als bestanden.
fn main() {
    println!("cargo::rerun-if-env-changed=DVHUB_TEST_PG");
    println!("cargo::rustc-check-cfg=cfg(dvhub_test_pg)");
    if std::env::var_os("DVHUB_TEST_PG").is_some() {
        println!("cargo::rustc-cfg=dvhub_test_pg");
    }
}
