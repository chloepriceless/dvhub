//! M37 Ladestand-Wächter je WR – Port der Wächter-Fälle aus Node `test/sungrow-m37-m36.test.js` @84694cce
//! (Begleitdienst/Zähler/Planung gehören zu `sungrow_second` bzw. zur Mehr-GX-Planung und sind dort offen).

use dvhub_sungrow::soc_guard::{SocCheck, SungrowSocGuard};

const MIN: f64 = 60_000.0;

fn ok(v: f64) -> SocCheck {
    SocCheck { soc_pct: Some(v), uncertain: false, reason: None, raw: Some(v) }
}

#[test]
fn einzelne_null_bei_96_wird_nicht_uebernommen() {
    let mut g = SungrowSocGuard::default();
    assert_eq!(g.check("slave", Some(96.0), 0.0), ok(96.0));
    let bad = g.check("slave", Some(0.0), 5_000.0);
    assert_eq!(bad.soc_pct, Some(96.0));
    assert!(bad.uncertain);
    assert_eq!(bad.reason, Some("soc_implausible"));
    assert_eq!(bad.raw, Some(0.0));
    assert_eq!(g.check("slave", Some(95.0), 10_000.0), ok(95.0));
}

#[test]
fn echter_verlauf_bleibt_sicher() {
    let mut g = SungrowSocGuard::default();
    let mut s = 0;
    while s <= 30 * 60 {
        let real = 90.0 - (10_000.0 / 9_600.0) * 100.0 * (f64::from(s) / 3600.0);
        let soc = real.floor();
        let r = g.check("slave", Some(soc), f64::from(s) * 1000.0);
        assert!(!r.uncertain, "bei {s} s, SoC {soc}");
        s += 5;
    }
}

#[test]
fn sprung_erst_nach_fuenf_lesungen_ueber_fuenf_minuten() {
    let mut g = SungrowSocGuard::default();
    g.check("master", Some(80.0), 0.0);
    let mut t = MIN;
    while t < 6.0 * MIN {
        let r = g.check("master", Some(50.0), t);
        assert_eq!(r.soc_pct, Some(80.0));
        assert!(r.uncertain);
        t += MIN;
    }
    let r = g.check("master", Some(50.0), 6.0 * MIN);
    assert_eq!(r.soc_pct, Some(50.0));
    assert_eq!(r.reason, Some("soc_rebased"));
    assert!(!g.check("master", Some(50.0), 6.0 * MIN + 5000.0).uncertain);
}

#[test]
fn nach_langer_pause_null_nicht_sofort() {
    let mut g = SungrowSocGuard::default();
    g.check("slave", Some(96.0), 0.0);
    let r = g.check("slave", Some(0.0), 120.0 * MIN);
    assert!(r.uncertain);
    assert_eq!(r.soc_pct, None, "nach mehr als 10 min nichts mehr zu halten: unbekannt, nie 0");
}

/// Zusatz (Hand-Mutation M3 überlebte die Node-Fälle): Zeit reicht, aber erst die 5. passende Lesung bestätigt.
#[test]
fn bestaetigung_braucht_auch_fuenf_lesungen() {
    let mut g = SungrowSocGuard::default();
    g.check("slave", Some(96.0), 0.0);
    for t in [1.0, 3.0, 5.0, 7.0] {
        let r = g.check("slave", Some(20.0), t * MIN);
        assert_eq!(r.soc_pct, Some(96.0), "bei {t} min noch gehalten (4 Lesungen, 6 min)");
        assert_eq!(r.reason, Some("soc_implausible"));
    }
    let r = g.check("slave", Some(20.0), 9.0 * MIN);
    assert_eq!(r.soc_pct, Some(20.0));
    assert_eq!(r.reason, Some("soc_rebased"));
}
