//! Baut HiGHS 1.12.0 (scipy-Fork `scipy/HiGHS` @ 4f96ee8, genau die Fassung in scipy 1.17.1) statisch.
//! Quellenliste = `_srcs`/`_cupdlp_srcs`/`_basiclu_srcs`/`_ipx_srcs` aus highs/meson.build des Forks (srcs.txt).
//! Konfiguration wie dort: 32-Bit-HighsInt (HIGHSINT64 aus), CUPDLP_CPU, kein ZLIB, C++17.
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("vendor/HiGHS");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    let target = env::var("TARGET").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    let mut conf = String::from("#ifndef HCONFIG_H_\n#define HCONFIG_H_\n#define CUPDLP_CPU\n#define HIGHS_HAVE_BUILTIN_CLZ\n");
    if arch == "x86_64" {
        conf.push_str("#define HIGHS_HAVE_MM_PAUSE\n");
    }
    conf.push_str(
        "#define HIGHS_GITHASH \"4f96ee8\"\n#define HIGHS_COMPILATION_DATE \"deprecated\"\n#define HIGHS_VERSION_MAJOR 1\n#define HIGHS_VERSION_MINOR 12\n#define HIGHS_VERSION_PATCH 0\n#endif\n",
    );
    let inc = out.join("inc");
    let _ = fs::create_dir_all(&inc);
    let _ = fs::write(inc.join("HConfig.h"), conf);

    let srcs = fs::read_to_string("srcs.txt").unwrap_or_default();
    let mut c = cc::Build::new();
    let mut cpp = cc::Build::new();
    for b in [&mut c, &mut cpp] {
        b.include(&inc).warnings(false).cargo_warnings(false).opt_level(3).define("NDEBUG", None);
        for d in [
            "extern",
            "extern/pdqsort",
            "extern/filereaderlp",
            "extern/zstr",
            "highs",
            "highs/interfaces",
            "highs/io",
            "highs/ipm",
            "highs/ipm/ipx",
            "highs/ipm/basiclu",
            "highs/lp_data",
            "highs/mip",
            "highs/model",
            "highs/parallel",
            "highs/pdlp",
            "highs/pdlp/cupdlp",
            "highs/presolve",
            "highs/qpsolver",
            "highs/simplex",
            "highs/test_kkt",
            "highs/util",
        ] {
            b.include(root.join(d));
        }
        if let Ok(extra) = env::var("DVHUB_HIGHS_CFLAGS") {
            for f in extra.split(|c: char| c.is_whitespace() || c == '\u{1f}').filter(|f| !f.is_empty()) {
                b.flag(f);
            }
        }
    }
    cpp.cpp(true).std("c++17");
    for line in srcs.lines().filter(|l| !l.trim().is_empty()) {
        let path = if let Some(rest) = line.strip_prefix("../") { root.join(rest) } else { root.join("highs").join(line) };
        println!("cargo:rerun-if-changed={}", path.display());
        if line.ends_with(".c") {
            c.file(path);
        } else {
            cpp.file(path);
        }
    }
    // Reihenfolge beim Binden: erst die C++-Teile, dann das C (basiclu, cupdlp), das sie brauchen.
    cpp.compile("highs_cpp");
    c.compile("highs_c");
    println!("cargo:rerun-if-env-changed=DVHUB_HIGHS_CFLAGS");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=srcs.txt");
    let _ = target;
}
