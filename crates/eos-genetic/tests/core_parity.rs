//! P1/P2 gegen die Python-Referenz (P4: „EOS 0.4.0rc3 + unsere Änderungen“, Commit in
//! `parity/fixtures/core/REFERENCE.json`; erzeugt mit `parity/core/make_fixtures.sh`, Liste
//! `parity/core/fixture-jobs.txt`). Die große Suite läuft über `parity/core/run_parity.sh`.
//!
//! Rechenprofil: seit #1518 summiert Python das Skalarprodukt der Eigenverbrauchstabelle in
//! Index-Reihenfolge ohne FMA (`fixed_order_dot`) – das ist `DotKernel::Sequential`, also das
//! Release-Profil. Kein OpenBLAS-Kern mehr als Referenz.
#![allow(clippy::unwrap_used)]

use eos_genetic::numpy::NumericProfile;
use eos_genetic::parity;
use serde_json::Value;

const REFERENCE: NumericProfile = NumericProfile::RELEASE;

fn dir(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("parity/fixtures/core").join(name)
}

fn diag(name: &str) -> Value {
    let text = std::fs::read_to_string(dir(name).join("result.json")).expect("result.json");
    serde_json::from_str::<Value>(&text).expect("json")["diag"].clone()
}

fn assert_p1(name: &str) {
    let r = parity::p1(&dir(name), REFERENCE);
    assert!(r.get("fehler").is_none(), "{name}: {r}");
    let n = r["p1_n"].as_u64().unwrap();
    assert!(n > 200, "{name}: {r}");
    assert_eq!(r["fitness_bitgleich"].as_u64(), Some(n), "{name}: {r}");
    assert_eq!(r["genome_gleich"].as_u64(), Some(n), "{name}: {r}");
    assert_eq!(r["extra_bitgleich"].as_u64(), Some(n), "{name}: {r}");
}

fn assert_p2(name: &str) {
    let r = parity::p2(&dir(name), true, REFERENCE);
    assert!(r.get("fehler").is_none(), "{name}: {r}");
    assert_eq!(r["bitgleich"], serde_json::json!(true), "{name}: {r}");
}

#[test]
fn p1_single_evaluations_bit_identical() {
    for name in ["smoke", "h1dm-1102-0800"] {
        assert_p1(name);
    }
}

#[test]
fn p2_fixed_seed_runs_bit_identical() {
    for name in ["smoke", "h1dm-1102-0800"] {
        assert_p2(name);
    }
}

/// Seit #1518 ist das Release-Profil das Profil der Referenz: keine Toleranz mehr.
#[test]
fn release_profile_is_reference_profile() {
    let r = parity::p1(&dir("smoke"), NumericProfile::RELEASE);
    assert_eq!(r["max_rel"].as_f64(), Some(0.0), "{r}");
}

/// Wie Python: ungleich lange Prognosereihen (Importpreis 12 Werte länger) und NaN am Ende der
/// Einspeisereihe (im params.json als null) – Python schneidet nach der Verfügbarkeitsprüfung auf den
/// Steuerhorizont bzw. kürzt den Tail; beide Läufe bitgleich zur Referenz (inkl. Tail-Plan).
#[test]
fn p2_uneven_lengths_and_nan_feed_in_like_python() {
    for name in ["smoke-longprice", "smoke-fitnan"] {
        assert_p2(name);
    }
}

/// Die neuen Fixtures decken wirklich ab, wofür sie stehen (Zähler aus dump_core.py): D greift,
/// Slot 0 wird geteilt. Schützt vor einer Neuerzeugung, die den Fall still verliert.
#[test]
fn p4_fixtures_cover_their_feature() {
    for name in ["smoke-gl-d", "smoke-midslot-gl-ev"] {
        assert!(diag(name)["peak_shaving_sims"].as_u64().unwrap_or(0) > 0, "{name}: D greift nicht");
    }
    for name in ["smoke-midslot-ev", "smoke-midslot-gl-ev"] {
        assert!(diag(name)["split_slot0_calls"].as_u64().unwrap_or(0) > 0, "{name}: Slot 0 nicht geteilt");
    }
    for name in ["smoke", "smoke-ev-socvalue"] {
        assert_eq!(diag(name)["split_slot0_calls"].as_u64(), Some(0), "{name}: Lauf auf Slotgrenze");
    }
}

/// D (#1531): Netzbezugsgrenze 8 kW unter der E-Auto-Leistung; ein gehaltener Akku deckt den
/// Bezug über der Grenze (Spitzenkappung).
#[test]
fn p1_p2_threshold_peak_shaving_d() {
    assert_p1("smoke-gl-d");
    assert_p2("smoke-gl-d");
}

/// E (#1532): Wertstufen über dem Ziel-SoC; `-reached`: Ziel schon erreicht, das E-Auto wird nur
/// wegen der Wert-Luft weiter optimiert.
#[test]
fn p1_p2_ev_soc_value_e() {
    for name in ["smoke-ev-socvalue", "smoke-ev-socvalue-reached"] {
        assert_p1(name);
        assert_p2(name);
    }
}

/// B4: Lauf mitten im Slot (10:07:30), E-Auto lädt, keine Grenze → Slot 0 wird geteilt.
#[test]
fn p1_p2_midslot_split_without_limit_b4() {
    assert_p1("smoke-midslot-ev");
    assert_p2("smoke-midslot-ev");
}

/// A neu (#1532), Fristfälle ohne eigene große Suite (Lauf meist 10:07:30, also mitten im Slot):
/// Max-Dauer ab Laufbeginn (Slot 13, 70 %), vergangene Frist mit Max-Dauer (Slot 10, 90 %) und ohne
/// (Ziel am Horizontende), Frist in Slot 0 (60 %), Frist vor dem Ladebeginn (gelockert), Ladebeginn
/// und Frist im selben Slot (Slot 12, 67 %, Auto kann vorher nicht laden). Die Referenz meldet je
/// Fall die erwartete Warnung bzw. den Fehler (Log in `$P4_DATA/core-fixtures`).
#[test]
fn p1_p2_ev_deadline_cases_a() {
    for name in [
        "smoke-ev-maxdur",
        "smoke-ev-passed",
        "smoke-ev-passed-only",
        "smoke-ev-slot0-deadline",
        "smoke-ev-dl-before-start",
        "smoke-ev-start-dl-same-slot",
    ] {
        assert_p1(name);
        assert_p2(name);
    }
}

/// C neu (#1531) `_grid_limit_ev_shift_candidates`: Grenze 4 kW unter der E-Auto-Leistung, hohes
/// Ziel. Die lokale Suche bewertet Kandidaten, die gekapptes E-Auto-Laden in Slots mit Luft
/// verschieben (`-c-shift`: 21 Bewertungen, 2 Verbesserungen; `midslot-`: Lauf mitten im Slot,
/// Slot 0 nimmt nichts auf). In den großen Suiten erzeugt kein Lauf solche Kandidaten.
#[test]
fn p1_p2_grid_limit_ev_shift_candidates_c() {
    for (name, improvements) in [("smoke-gl-c-shift", 2), ("smoke-midslot-gl-c-shift", 0)] {
        let text = std::fs::read_to_string(dir(name).join("result.json")).expect("result.json");
        let ls = serde_json::from_str::<Value>(&text).expect("json")["fitness_history"]["local_search"].clone();
        assert!(ls["evaluations"].as_i64().unwrap_or(0) > 0, "{name}: Python bewertet keine Grenz-Kandidaten: {ls}");
        assert_eq!(ls["improvements"].as_i64(), Some(improvements), "{name}: {ls}");
        assert_p1(name);
        let r = parity::p2(&dir(name), true, REFERENCE);
        assert_eq!(r["bitgleich"], serde_json::json!(true), "{name}: {r}");
        assert!(r["local_grid_limit_candidates"].as_i64().unwrap_or(0) > 0, "{name}: {r}");
    }
}

/// rc3-DC-Freigabe (#1397) in der geteilten Slot 0 und in der E-Auto-Grenzsuche: nur mit
/// Direktvermarktung ist `dc_charge` ein Gen (sonst überall 1, die Regel greift nie). Die Zähler der
/// Referenz belegen: Slot 0 mit DC-Erlaubnis 0, davon Fälle, in denen nur ein Teil neutral war
/// (`split_dc_mixed`, „nur wenn jeder Teil neutral“), und Läufe, in denen die Grenze das E-Auto senkte
/// (die Wiederholung beginnt mit der Plan-Erlaubnis). `gldm-c-shift`: dazu C-Kandidaten (1 Verbesserung).
#[test]
fn p1_p2_dc_permission_split_and_ev_limit_rc3() {
    for (name, mixed, ev_limit) in
        [("smoke-midslot-dm-ev", true, false), ("smoke-midslot-gldm-ev", true, true), ("smoke-gldm-c-shift", false, true)]
    {
        let d = diag(name);
        assert_eq!(d["split_dc_mixed"].as_u64().unwrap_or(0) > 0, mixed, "{name}: {d}");
        assert_eq!(d["ev_limit_sims"].as_u64().unwrap_or(0) > 0, ev_limit, "{name}: {d}");
        assert_p1(name);
        assert_p2(name);
    }
}

/// Mitten im Slot mit Grenze (C-Teilung + D) und Wertstufen (E).
#[test]
fn p1_p2_midslot_limit_and_soc_value() {
    assert_p1("smoke-midslot-gl-ev");
    assert_p2("smoke-midslot-gl-ev");
}
