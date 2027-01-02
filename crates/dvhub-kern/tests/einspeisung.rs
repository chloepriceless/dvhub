//! Rücklese-Prüfung nach dem Write und DV-Einspeise-Abläufe (Sequenzen, Sichern/Zurückstellen, Tagesbudget, Backoff,
//! abgelehnte Sperre, feste Einspeisegrenze).
//!
//! Fälle nach den Node-Tests @84694cce (`control-write-verify.test.js`, `dv-control-sequence*.test.js`,
//! `dv-seq-budget.test.js`, `dv-release-backoff.test.js`, `dv-lock-refused.test.js`, `dv-feedin-limit.test.js`).

mod common;

use common::{Lauf, NOON, Spur, events, lauf};
use dvhub_core::{Ctx, Slice};
use dvhub_record::write::{Action, Kind};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

fn grund_cfg() -> Value {
    json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {
            "gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000}
        },
        "schedule": {"rules": [], "defaultGridSetpointW": -50,
            "controlWriteVerify": {"enabled": true, "delayMs": 4000, "minIntervalMs": 30000}},
        "dvControl": {"enabled": false}
    })
}

async fn dv(l: &Lauf, feed_in: bool, explicit: bool, reason: Option<&str>) -> Value {
    let cfg = l.kern.ctx.config.effective();
    let mut st = l.kern.st.lock().await;
    l.kern.apply_dv_victron_control(&mut st, &cfg, feed_in, explicit, reason).await;
    st.ctrl.clone()
}

// ------------------------------------------------------------------------------------------------------------------
// Rücklese-Prüfung
// ------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn rueckleseprüfung_bestaetigt_nach_der_frist() {
    let l = lauf("verify-ok", grund_cfg()).await;
    l.leser.set(2700, &[0xffce]); // −50 als int16
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take().len(), 1);
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["lastWrite"]["gridSetpointW"]["words"], json!([0xffce]), "lastWrite trägt die kodierten Wörter");
    assert_eq!(s["lastWrite"]["gridSetpointW"]["writeType"], "int16");
    l.clock.advance(3_000);
    l.kern.run_due_write_verifies().await;
    assert!(l.leser.reads.lock().expect("Sperre").is_empty(), "vor delayMs wird nicht gelesen");
    l.clock.advance(1_000);
    l.kern.run_due_write_verifies().await;
    let r = l.leser.reads.lock().expect("Sperre").clone();
    assert_eq!((r.len(), r[0].fc, r[0].address, r[0].quantity), (1, 3, 2700, 1));
    assert_eq!(events(&l.kern, "control_write_verified"), vec![json!({"target": "gridSetpointW", "value": -50, "transport": "modbus"})]);
    // Keepalive wird nicht geprüft
    l.clock.advance(30_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take()[0].3, Action::Keepalive);
    l.clock.advance(5_000);
    l.kern.run_due_write_verifies().await;
    assert_eq!(l.leser.reads.lock().expect("Sperre").len(), 1);
}

#[tokio::test]
async fn rueckleseprüfung_abweichung_schreibt_neu_und_eskaliert_nach_drei() {
    let l = lauf("verify-bad", grund_cfg()).await;
    l.leser.set(2700, &[0]);
    for i in 1..=3 {
        l.kern.evaluate_schedule().await;
        assert_eq!(l.spur.take().len(), 1, "Runde {i}: ohne lastWrite schreibt der Takt neu");
        l.clock.advance(30_000);
        l.kern.run_due_write_verifies().await;
        let s = l.kern.ctx.state.get(Slice::Schedule);
        assert!(s["lastWrite"]["gridSetpointW"].is_null(), "Runde {i}: unbestätigt → lastWrite weg");
    }
    let un = events(&l.kern, "control_write_unconfirmed");
    assert_eq!(un.len(), 3);
    assert_eq!(
        un[0],
        json!({"target": "gridSetpointW", "expected": -50, "actual": [0], "source": "default", "mismatches": 1, "retryVia": "next_assert"})
    );
    assert_eq!(events(&l.kern, "control_write_verify_failed").len(), 1);
    // wieder richtig → erholt
    l.leser.set(2700, &[0xffce]);
    l.kern.evaluate_schedule().await;
    l.clock.advance(30_000);
    l.kern.run_due_write_verifies().await;
    assert_eq!(events(&l.kern, "control_write_verify_recovered").len(), 1);
}

#[tokio::test]
async fn rueckleseprüfung_lesefehler_nur_protokoll() {
    let l = lauf("verify-err", grund_cfg()).await;
    l.leser.fail.lock().expect("Sperre").insert(2700, "timeout".into());
    l.kern.evaluate_schedule().await;
    l.clock.advance(4_000);
    l.kern.run_due_write_verifies().await;
    assert_eq!(
        events(&l.kern, "control_write_verify_error"),
        vec![json!({"target": "gridSetpointW", "expected": -50, "error": "timeout"})]
    );
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert!(!s["lastWrite"]["gridSetpointW"].is_null(), "Lesefehler ändert nichts");
}

#[tokio::test]
async fn dv_direktregister_wird_zurueckgelesen() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("verify-dv", cfg).await;
    l.leser.set(2707, &[0]);
    dv(&l, false, true, Some("dv_forced_off")).await;
    assert_eq!(l.spur.take(), vec![("feedExcessDcPv".into(), 0.0, Kind::Write, Action::ProtectiveLimit)]);
    l.clock.advance(4_000);
    l.kern.run_due_write_verifies().await;
    assert_eq!(events(&l.kern, "control_write_verified").len(), 1);
}

/// Zwei gleichzeitig fällige Rücklese-Prüfungen laufen wie Nodes Timer in Anlege-Reihenfolge (vorher zufällig je Lauf).
#[tokio::test]
async fn rueckleseprüfungen_in_anlege_reihenfolge() {
    for i in 0..24 {
        let mut cfg = grund_cfg();
        cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
        let l = lauf(&format!("verify-reihe-{i}"), cfg).await;
        l.leser.set(2700, &[0xffce]);
        l.leser.set(2707, &[0]);
        l.kern.evaluate_schedule().await;
        dv(&l, false, true, Some("dv_forced_off")).await;
        assert_eq!(l.spur.take().len(), 3, "Sollwert, DV-Rückstellung, DV-Sperre");
        l.clock.advance(4_000);
        l.kern.run_due_write_verifies().await;
        let r: Vec<u16> = l.leser.reads.lock().expect("Sperre").iter().map(|x| x.address).collect();
        assert_eq!(r, vec![2700, 2707], "Lauf {i}");
    }
}

/// Weicht die Rücklesung eines DV-Punkts ab, schreibt DVhub ihn erneut (bewusst anders als Node, P02-39): höchstens einmal
/// je Rückleseprüfung, nach drei Abweichungen in Folge erst nach der bestehenden Wartezeit (Sperre 10 min, Freigabe 5 min).
#[tokio::test]
async fn unbestaetigte_dv_sperre_wird_erneut_geschrieben() {
    for (feed_in, wert, falsch, wartezeit) in [(false, 0.0, 1_u16, 600_000), (true, 1.0, 0, 300_000)] {
        let mut cfg = grund_cfg();
        cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
        let l = lauf(&format!("verify-dv-neu-{feed_in}"), cfg).await;
        let takt = async || dv(&l, feed_in, false, Some("dv_forced_off")).await;
        l.leser.set(2707, &[falsch]);
        for runde in 1..=3 {
            let c = takt().await;
            assert_eq!(
                l.spur.take().iter().map(|w| (w.0.as_str(), w.1)).collect::<Vec<_>>(),
                vec![("feedExcessDcPv", wert)],
                "Runde {runde}"
            );
            assert_eq!(c["_lastDvFeedIn"], json!(feed_in), "Stand bleibt sichtbar");
            takt().await;
            assert!(l.spur.take().is_empty(), "vor der Rückleseprüfung kein zweiter Write");
            l.clock.advance(30_000);
            l.kern.run_due_write_verifies().await;
        }
        l.clock.advance(wartezeit - 1_000);
        takt().await;
        assert!(l.spur.take().is_empty(), "nach drei Abweichungen gilt die Wartezeit");
        l.clock.advance(1_000);
        takt().await;
        assert_eq!(l.spur.take().len(), 1);
        // angekommen → Ruhe
        l.leser.set(2707, &[wert as u16]);
        l.clock.advance(30_000);
        l.kern.run_due_write_verifies().await;
        assert_eq!(events(&l.kern, "control_write_verify_recovered").len(), 1);
        l.clock.advance(900_000);
        takt().await;
        assert!(l.spur.take().is_empty(), "bestätigt: kein weiterer Write");
    }
}

/// Scheitert der erneute Write, bleibt er vorgemerkt, aber nicht in jedem Takt. Im Not-Halt schreibt DVhub nicht nach (H-8).
#[tokio::test]
async fn unbestaetigte_dv_sperre_ohne_dauerfeuer_und_nicht_im_nothalt() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("verify-dv-halt", cfg).await;
    l.leser.set(2707, &[1]);
    dv(&l, false, false, Some("dv_forced_off")).await;
    l.spur.take();
    l.clock.advance(30_000);
    l.kern.run_due_write_verifies().await;
    l.kern.st.lock().await.ctrl["discretionaryWritesPaused"] = json!(true);
    dv(&l, false, false, Some("dv_forced_off")).await;
    assert!(l.spur.take().is_empty(), "im Not-Halt kein erneuter Write");
    l.kern.st.lock().await.ctrl["discretionaryWritesPaused"] = json!(false);
    dv(&l, false, false, Some("dv_forced_off")).await;
    assert_eq!(l.spur.take().len(), 1, "danach nachgeholt");
    // Wieder nicht angekommen, und der erneute Write scheitert: höchstens ein Versuch je Prüfabstand (30 s), nicht je Takt.
    l.clock.advance(30_000);
    l.kern.run_due_write_verifies().await;
    l.spur.fail.lock().expect("Sperre").insert("feedExcessDcPv".into(), ("timeout".into(), None));
    for _ in 0..30 {
        dv(&l, false, false, Some("dv_forced_off")).await;
        l.clock.advance(1_000);
    }
    assert_eq!(l.spur.take().len(), 1, "kein Write in jedem Takt");
    dv(&l, false, false, Some("dv_forced_off")).await;
    assert_eq!(l.spur.take().len(), 1, "bleibt vorgemerkt");
}

/// Handbefehl „Einspeisen“: Die Rücklesung vergleicht mit dem geschriebenen Wert, ein richtiges Register bleibt in Ruhe.
#[tokio::test]
async fn handbefehl_einspeisen_wird_richtig_verglichen() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("verify-dv-hand", cfg).await;
    l.leser.set(2707, &[1]);
    let mut st = l.kern.st.lock().await;
    let r = l.kern.apply_control_target(&mut st, "feedExcessDcPv", 1.0, "api_manual_write", &Default::default()).await;
    drop(st);
    assert_eq!(r["ok"], true, "{r}");
    l.clock.advance(30_000);
    l.kern.run_due_write_verifies().await;
    assert!(events(&l.kern, "control_write_unconfirmed").is_empty());
    assert_eq!(events(&l.kern, "control_write_verified").len(), 1);
}

// ------------------------------------------------------------------------------------------------------------------
// Sequenzen
// ------------------------------------------------------------------------------------------------------------------

/// Fronius-ähnlich (SunSpec M123/M124): Sperren = Grenze 0 % + Ena 1 (Kundenwert sichern), Freigeben = zurückstellen.
fn seq_cfg() -> Value {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["wMaxLimPct"] = json!({"enabled": true, "address": 40242, "scale": 0.01});
    cfg["controlWrite"]["wMaxLimEna"] = json!({"enabled": true, "address": 40246});
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "sequence": {
        "0": [{"point": "wMaxLimPct", "value": 0, "saveBefore": true}, {"point": "wMaxLimEna", "value": 1}],
        "1": [{"point": "wMaxLimPct", "restore": true, "restoreDefault": 100}, {"point": "wMaxLimEna", "value": 0}]
    }}});
    cfg
}

#[tokio::test]
async fn sequenz_sichert_sperrt_und_stellt_zurueck() {
    let l = lauf("seq", seq_cfg()).await;
    l.leser.set(40242, &[8000]); // Kunde: 80 %
    let c = dv(&l, false, true, Some("dv_forced_off")).await;
    assert_eq!(
        l.spur.take(),
        vec![
            ("wMaxLimPct".into(), 0.0, Kind::SequenceStep, Action::ProtectiveLimit),
            ("wMaxLimEna".into(), 1.0, Kind::SequenceStep, Action::ProtectiveLimit)
        ]
    );
    assert_eq!(c["_dvSeqSaved"], json!({"wMaxLimPct": 80}));
    assert_eq!(c["_lastDvFeedIn"], false);
    assert_eq!(c["dvSeqBudget"]["count"], 1);
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let file: Value = serde_json::from_str(&std::fs::read_to_string(l.dir.join("dv_seq_saved.json")).expect("Datei")).expect("JSON");
    assert_eq!(file, json!({"wMaxLimPct": 80}));
    let day: Value = serde_json::from_str(&std::fs::read_to_string(l.dir.join("dv_seq_writeday.json")).expect("Datei")).expect("JSON");
    assert_eq!(day, json!({"key": "Tue Dec 08 2026", "count": 1}));
    // Freigeben
    let c = dv(&l, true, true, Some("dv_release")).await;
    assert_eq!(
        l.spur.take(),
        vec![("wMaxLimPct".into(), 80.0, Kind::Restore, Action::Command), ("wMaxLimEna".into(), 0.0, Kind::SequenceStep, Action::Command)]
    );
    assert_eq!(c["_dvSeqSaved"], json!({}));
    assert_eq!(c["dvControl"]["feedExcessDcPv"], json!({"ok": true, "value": 1}));
    assert_eq!(c["dvSeqBudget"]["count"], 2);
}

#[tokio::test]
async fn sequenz_ohne_lesbaren_kundenwert_sperrt_nicht() {
    let l = lauf("seq-noread", seq_cfg()).await;
    let c = dv(&l, false, true, Some("dv_forced_off")).await;
    assert!(l.spur.take().is_empty(), "Sichern gescheitert → keine Sperre");
    assert_eq!(c["dvControl"]["feedExcessDcPv"], json!({"ok": false, "error": "timeout"}));
    assert!(c.get("_lastDvFeedIn").is_none());
}

#[tokio::test]
async fn erste_freigabe_nach_dem_start_nur_eigene_sperre() {
    let l = lauf("seq-boot", seq_cfg()).await;
    let c = dv(&l, true, false, None).await;
    assert!(l.spur.take().is_empty());
    assert_eq!(c["dvControl"]["feedExcessDcPv"], json!({"ok": true, "value": 1, "skipped": "no_own_block"}));
    assert_eq!(
        events(&l.kern, "dv_release_skipped_no_own_block"),
        vec![json!({"flag": "feedExcessDcPv", "points": ["wMaxLimPct", "wMaxLimEna"]})]
    );
}

#[tokio::test]
async fn gesicherter_wert_ueberlebt_den_neustart() {
    let l = lauf("seq-restart", seq_cfg()).await;
    l.leser.set(40242, &[5000]);
    dv(&l, false, true, Some("dv_forced_off")).await;
    l.spur.take();
    // Neustart im selben Ordner: Sicherung kommt aus der Datei, die Boot-Freigabe stellt sie zurück
    let dir = l.dir.clone();
    drop(l);
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = seq_cfg();
    lc.raw_config = seq_cfg();
    let clock = FakeClock::new(NOON + 60_000);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock), dvhub_core::paths::Paths::for_tests(&dir));
    let spur = Arc::new(Spur::default());
    ctx.gate = spur.clone();
    let kern = dvhub_kern::service::boot(&ctx).await;
    let cfg = kern.ctx.config.effective();
    let mut st = kern.st.lock().await;
    assert_eq!(st.ctrl["_dvSeqSaved"], json!({"wMaxLimPct": 50}));
    assert_eq!(st.ctrl["dvSeqBudget"]["count"], 1, "Tageszähler aus der Datei");
    kern.apply_dv_victron_control(&mut st, &cfg, true, false, None).await;
    assert_eq!(spur.take()[0], ("wMaxLimPct".into(), 50.0, Kind::Restore, Action::AutoRestore));
}

#[tokio::test]
async fn tagesbudget_haelt_die_freigabe() {
    let l = lauf("seq-budget", seq_cfg()).await;
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_dvSeqWriteDay"] = json!({"key": "Tue Dec 08 2026", "count": 20});
        st.ctrl["dvSeqBudget"] = json!({"day": "Tue Dec 08 2026", "count": 20, "left": 0, "max": 20});
        st.ctrl["_lastDvFeedIn"] = json!(false);
        st.ctrl["_dvSeqSaved"] = json!({"wMaxLimPct": 80});
    }
    let c = dv(&l, true, false, None).await;
    assert!(l.spur.take().is_empty(), "Budget erschöpft → nichts schreiben");
    assert_eq!(c["dvControl"]["feedExcessDcPv"], json!({"ok": false, "budgetHold": true}));
    let b = events(&l.kern, "dv_control_seq_budget");
    assert_eq!(b.len(), 1);
    assert_eq!(b[0]["count"], 20);
    dv(&l, true, false, None).await;
    assert_eq!(events(&l.kern, "dv_control_seq_budget").len(), 1, "einmal je Tag");
    // Sperren (Pflicht) ist vom Budget ausgenommen
    l.leser.set(40242, &[8000]);
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_lastDvFeedIn"] = json!(true);
    }
    dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(l.spur.take().len(), 2);
    // neuer Tag → Zähler beginnt neu
    l.clock.advance(86_400_000);
    let c = dv(&l, true, false, None).await;
    assert_eq!(l.spur.take().len(), 2);
    assert_eq!(c["dvSeqBudget"]["day"], "Wed Dec 09 2026");
    assert_eq!(c["dvSeqBudget"]["count"], 1);
}

#[tokio::test]
async fn freigabe_backoff_nach_drei_fehlern() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("backoff", cfg).await;
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_lastDvFeedIn"] = json!(false);
    }
    l.spur.fail.lock().expect("Sperre").insert("feedExcessDcPv".into(), ("timeout".into(), None));
    for _ in 0..3 {
        dv(&l, true, false, None).await;
        assert_eq!(l.spur.take().len(), 1);
    }
    let c = dv(&l, true, false, None).await;
    assert!(l.spur.take().is_empty(), "im Backoff kein Versuch");
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["backoff"], true);
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["fails"], 3);
    // ausdrücklich (DV-Befehl) geht durch
    dv(&l, true, true, None).await;
    assert_eq!(l.spur.take().len(), 1);
    l.clock.advance(300_000);
    l.spur.fail.lock().expect("Sperre").clear();
    let c = dv(&l, true, false, None).await;
    assert_eq!(l.spur.take().len(), 1, "nach 5 min wieder");
    assert_eq!(c["_dvReleaseBackoff"]["feedExcessDcPv"]["fails"], 0);
    let err = events(&l.kern, "dv_victron_write_error");
    assert_eq!(err[2]["fails"], 3);
    assert_eq!(err[2]["retryAt"], NOON + 300_000);
}

#[tokio::test]
async fn abgelehnte_sperre_wartet_zehn_minuten() {
    let mut cfg = seq_cfg();
    cfg["controlWrite"]["wMaxLimEna"]["verify"] = json!(true);
    let l = lauf("refused", cfg).await;
    l.leser.set(40242, &[8000]);
    l.leser.set(40246, &[0]); // Gerät nimmt Ena = 1 nicht an
    for i in 1..=3 {
        let c = dv(&l, false, false, Some("negative_price_protection")).await;
        assert_eq!(l.spur.take().len(), 2, "Versuch {i}");
        assert_eq!(c["dvControl"]["feedExcessDcPv"]["stepsWritten"], 2);
        assert_eq!(c["_dvPartialBlock"], true);
    }
    assert_eq!(events(&l.kern, "dv_seq_readback_mismatch").len(), 3);
    assert_eq!(events(&l.kern, "dv_lock_refused_hold").len(), 1);
    let c = dv(&l, false, false, Some("negative_price_protection")).await;
    assert!(l.spur.take().is_empty(), "Sperre gehalten");
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["refusedHold"], true);
    l.clock.advance(600_000);
    l.leser.set(40246, &[1]);
    let c = dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(l.spur.take().len(), 2);
    assert_eq!(c["_lastDvFeedIn"], false);
    assert_eq!(c["_dvLockRefused"]["feedExcessDcPv"]["fails"], 0);
}

#[tokio::test]
async fn optionaler_punkt_ohne_register_wird_uebersprungen() {
    let mut cfg = seq_cfg();
    cfg["controlWrite"]["outWRte"] = json!({"enabled": true, "address": 40250});
    cfg["dvControl"]["feedExcessDcPv"]["sequence"]["0"] = json!([
        {"point": "outWRte", "value": 0, "saveBefore": true, "optional": true},
        {"point": "wMaxLimPct", "value": 0, "saveBefore": true},
        {"point": "wMaxLimEna", "value": 1}
    ]);
    let l = lauf("optional", cfg).await;
    l.leser.fail.lock().expect("Sperre").insert(40250, "modbus exception 2 illegal data address".into());
    l.leser.set(40242, &[8000]);
    let c = dv(&l, false, true, Some("dv_forced_off")).await;
    let ops: Vec<String> = l.spur.take().into_iter().map(|o| o.0).collect();
    assert_eq!(ops, vec!["wMaxLimPct", "wMaxLimEna"]);
    assert_eq!(c["_lastDvFeedIn"], false);
}

#[tokio::test]
async fn zurueckstellen_mit_ausnahme_aber_schon_gesetzt() {
    let l = lauf("already", seq_cfg()).await;
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_lastDvFeedIn"] = json!(false);
        st.ctrl["_dvSeqSaved"] = json!({"wMaxLimPct": 80});
    }
    l.spur.fail.lock().expect("Sperre").insert("wMaxLimPct".into(), ("modbus exception 4".into(), Some(4)));
    l.leser.set(40242, &[8000]);
    let c = dv(&l, true, true, None).await;
    assert_eq!(events(&l.kern, "dv_seq_restore_already_set").len(), 1);
    assert_eq!(c["_dvSeqSaved"], json!({}));
    assert_eq!(c["_lastDvFeedIn"], true);
}

#[tokio::test]
async fn feste_einspeisegrenze_sichern_und_zurueck() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 40300});
    let l = lauf("limit", cfg).await;
    l.leser.set(40300, &[12000]);
    l.kern.apply_dv_feed_in_limit(Some(4999.7)).await.expect("gesetzt");
    assert_eq!(l.spur.take(), vec![("dvFeedInLimitW".into(), 5000.0, Kind::SequenceStep, Action::ProtectiveLimit)]);
    assert_eq!(events(&l.kern, "dv_feedin_limit_write"), vec![json!({"limitW": 5000})]);
    l.kern.apply_dv_feed_in_limit(None).await.expect("zurück");
    assert_eq!(l.spur.take(), vec![("dvFeedInLimitW".into(), 12000.0, Kind::Restore, Action::AutoRestore)]);
    let c = l.kern.st.lock().await.ctrl.clone();
    assert_eq!(c["_dvSeqSaved"], json!({}));
}

#[tokio::test]
async fn feste_einspeisegrenze_im_not_halt_ablauf_zurueck() {
    // Node: der Schiedsrichter (`dvhub-watch`) ruft applyDvFeedInLimit(null) in setEmergencyStop → haltNeutralize
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 40300});
    let l = lauf("limit-halt", cfg).await;
    l.leser.set(40300, &[12000]);
    l.kern.apply_dv_feed_in_limit(Some(3000.0)).await.expect("gesetzt");
    l.spur.take();
    let cfgv = l.kern.ctx.config.effective();
    let mut st = l.kern.st.lock().await;
    st.ctrl["discretionaryWritesPaused"] = json!(true);
    st.ctrl["_notHaltNeutralizing"] = json!(true);
    l.kern.apply_dv_feed_in_limit_locked(&mut st, &cfgv, None).await.expect("zurück");
    drop(st);
    assert_eq!(l.spur.take(), vec![("dvFeedInLimitW".into(), 12000.0, Kind::Restore, Action::HaltNeutralize)]);
}

/// Lassen sich die Kundenwerte nicht speichern, wird die Sperre nicht geschrieben.
#[tokio::test]
async fn ohne_gespeicherte_kundenwerte_keine_sperre() {
    let l = lauf("seq-nospeichern", seq_cfg()).await;
    l.leser.set(40242, &[8000]);
    std::fs::create_dir_all(l.dir.join("dv_seq_saved.json/x")).expect("Ordner");
    let c = dv(&l, false, true, Some("dv_forced_off")).await;
    assert_eq!(l.spur.take(), vec![]);
    assert_eq!(c["_dvSeqSaved"], json!({}));
}

/// Sperre mit Ablaufzeit im Gerät (Fronius): erneuert vor Ablauf, ohne Annahme durch das Gerät gemeldet und nicht weiter.
#[tokio::test]
async fn sperre_mit_ablaufzeit_wird_erneuert() {
    for nimmt_an in [true, false] {
        let mut cfg = seq_cfg();
        cfg["controlWrite"]["inOutWRteRvrtTms"] = json!({"enabled": true, "address": 40260});
        cfg["dvControl"]["feedExcessDcPv"]["refreshEveryMs"] = json!(120_000);
        cfg["dvControl"]["feedExcessDcPv"]["sequence"]["0"] = json!([
            {"point": "inOutWRteRvrtTms", "value": 300, "saveBefore": true, "optional": true, "confirm": true},
            {"point": "wMaxLimPct", "value": 0, "saveBefore": true}
        ]);
        let l = lauf(if nimmt_an { "ablauf" } else { "ohne-ablauf" }, cfg).await;
        l.leser.set(40260, &[if nimmt_an { 300 } else { 0 }]);
        l.leser.set(40242, &[8000]);
        dv(&l, false, false, Some("negative_price_protection")).await;
        assert_eq!(l.spur.take().len(), 2);
        if !nimmt_an {
            l.clock.advance(121_000);
            dv(&l, false, false, Some("negative_price_protection")).await;
            assert!(l.spur.take().is_empty(), "ohne Frist nicht weiter nachschreiben");
            continue;
        }
        l.clock.advance(60_000);
        dv(&l, false, false, Some("negative_price_protection")).await;
        assert!(l.spur.take().is_empty(), "noch nicht fällig");
        l.clock.advance(61_000);
        dv(&l, false, false, Some("negative_price_protection")).await;
        let ops: Vec<String> = l.spur.take().into_iter().map(|o| o.0).collect();
        assert_eq!(ops, vec!["inOutWRteRvrtTms", "wMaxLimPct"]);
        l.clock.advance(121_000);
        dv(&l, false, false, Some("negative_price_protection")).await;
        assert_eq!(l.spur.take().len(), 2);
    }
}

/// Sperr-Folge wie beim ausgelieferten Profil: erst die Ablaufzeit im Gerät, dann die Sperre selbst.
fn ablauf_cfg() -> Value {
    let mut cfg = seq_cfg();
    cfg["controlWrite"]["inOutWRteRvrtTms"] = json!({"enabled": true, "address": 40260});
    cfg["dvControl"]["feedExcessDcPv"]["refreshEveryMs"] = json!(120_000);
    cfg["dvControl"]["feedExcessDcPv"]["sequence"] = json!({
        "0": [
            {"point": "inOutWRteRvrtTms", "value": 300, "saveBefore": true, "optional": true, "confirm": true},
            {"point": "wMaxLimPct", "value": 0, "saveBefore": true},
            {"point": "wMaxLimEna", "value": 1}
        ],
        "1": [
            {"point": "wMaxLimPct", "restore": true, "restoreDefault": 100},
            {"point": "inOutWRteRvrtTms", "restore": true, "optional": true},
            {"point": "wMaxLimEna", "value": 0}
        ]
    });
    cfg
}

fn punkte(l: &Lauf) -> Vec<(String, f64)> {
    l.spur.take().into_iter().map(|o| (o.0, o.1)).collect()
}

fn p(name: &str, v: f64) -> (String, f64) {
    (name.to_string(), v)
}

/// Lehnt das Gerät die Ablaufzeit ab, wird trotzdem abgeregelt.
#[tokio::test]
async fn abgelehnte_ablaufzeit_verhindert_die_sperre_nicht() {
    let l = lauf("ablauf-abgelehnt", ablauf_cfg()).await;
    l.leser.set(40260, &[0]);
    l.leser.set(40242, &[8000]);
    l.spur.fail.lock().expect("Sperre").insert("inOutWRteRvrtTms".into(), ("modbus exception 3".into(), Some(3)));
    let c = dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["ok"], true, "{c}");
    assert_eq!(punkte(&l), vec![p("inOutWRteRvrtTms", 300.0), p("wMaxLimPct", 0.0), p("wMaxLimEna", 1.0)]);
}

/// Bricht die Sperre nach der Ablaufzeit oder mitten in der Folge ab, stellt die Freigabe die Kundenwerte her.
#[tokio::test]
async fn teilsperre_mit_ablaufzeit_wird_zurueckgestellt() {
    for bricht in ["wMaxLimPct", "wMaxLimEna"] {
        let l = lauf(&format!("ablauf-teil-{bricht}"), ablauf_cfg()).await;
        l.leser.set(40260, &[0]);
        l.leser.set(40242, &[8000]);
        l.spur.fail.lock().expect("Sperre").insert(bricht.into(), ("modbus exception 4".into(), Some(4)));
        dv(&l, false, false, Some("negative_price_protection")).await;
        l.spur.take();
        l.spur.fail.lock().expect("Sperre").clear();
        let c = dv(&l, true, true, None).await;
        assert_eq!(punkte(&l), vec![p("wMaxLimPct", 80.0), p("inOutWRteRvrtTms", 0.0), p("wMaxLimEna", 0.0)], "{bricht}");
        assert_eq!(c["_dvSeqSaved"], json!({}), "{bricht}");
    }
}

/// Lesefehler mitten im Vorab-Lesen: nichts schreiben, keine halbe Sicherung.
#[tokio::test]
async fn lesefehler_beim_sichern_mit_ablaufzeit() {
    let l = lauf("ablauf-lesefehler", ablauf_cfg()).await;
    l.leser.set(40260, &[0]);
    let c = dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(punkte(&l), vec![]);
    assert_eq!(c["_dvSeqSaved"], json!({}));
}

/// Sicherung aus der Vorversion (ohne Ablaufzeit): Freigabe lässt das Register in Ruhe, das Nachschreiben sichert es erst.
#[tokio::test]
async fn alte_sicherung_ohne_ablaufzeit() {
    for freigeben in [true, false] {
        let l = lauf(if freigeben { "alt-frei" } else { "alt-neu" }, ablauf_cfg()).await;
        l.leser.set(40260, &[if freigeben { 0 } else { 300 }]);
        {
            let mut st = l.kern.st.lock().await;
            st.ctrl["_lastDvFeedIn"] = json!(false);
            st.ctrl["_dvSeqSaved"] = json!({"wMaxLimPct": 80});
        }
        if freigeben {
            let c = dv(&l, true, true, None).await;
            assert_eq!(punkte(&l), vec![p("wMaxLimPct", 80.0), p("wMaxLimEna", 0.0)]);
            assert_eq!(c["_dvSeqSaved"], json!({}));
        } else {
            let c = dv(&l, false, false, Some("negative_price_protection")).await;
            assert_eq!(punkte(&l), vec![p("inOutWRteRvrtTms", 300.0), p("wMaxLimPct", 0.0), p("wMaxLimEna", 1.0)]);
            assert_eq!(c["_dvSeqSaved"]["wMaxLimPct"], 80, "Kundenwert bleibt");
        }
    }
}

/// Das Tagesbudget hält weder das Sperren noch das Nachschreiben auf; die Freigabe bleibt gebremst.
#[tokio::test]
async fn erschoepftes_budget_haelt_das_nachschreiben_nicht_auf() {
    let l = lauf("ablauf-budget", ablauf_cfg()).await;
    l.leser.set(40260, &[300]);
    l.leser.set(40242, &[8000]);
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_dvSeqWriteDay"] = json!({"key": "Tue Dec 08 2026", "count": 20});
    }
    dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(punkte(&l).len(), 3);
    l.clock.advance(121_000);
    dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(punkte(&l).len(), 3);
    let c = dv(&l, true, false, None).await;
    assert_eq!(punkte(&l), vec![]);
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["budgetHold"], true);
}

fn ohne_frist_gemeldet(l: &Lauf) -> bool {
    l.kern.ctx.state.warnings_json().to_string().contains("dv_block_without_deadline")
}

async fn sperre(l: &Lauf) {
    dv(l, false, false, Some("negative_price_protection")).await;
}

/// Ablaufzeit-Lauf mit Werten am Gerät, bereits gesperrt.
async fn gesperrt(name: &str, ablauf: u16) -> Lauf {
    let l = lauf(name, ablauf_cfg()).await;
    l.leser.set(40260, &[ablauf]);
    l.leser.set(40242, &[8000]);
    sperre(&l).await;
    l.spur.take();
    l
}

async fn nach(l: &Lauf, s: u64) -> Vec<(String, f64)> {
    l.clock.advance(s as i64 * 1000);
    sperre(l).await;
    punkte(l)
}

/// Ein Lesefehler bei der Nachkontrolle sagt nichts über das Gerät: weiter erneuern, nichts melden.
#[tokio::test]
async fn lesefehler_bei_der_nachkontrolle_erneuert_weiter() {
    let l2 = gesperrt("frist-lesefehler-2", 300).await;
    l2.leser.fail.lock().expect("Sperre").insert(40260, "timeout".into());
    assert_eq!(nach(&l2, 121).await.len(), 3);
    assert_eq!(nach(&l2, 121).await.len(), 3);
    assert!(!ohne_frist_gemeldet(&l2));
}

/// Zählt das Gerät die Zeit herunter, ist sie angenommen.
#[tokio::test]
async fn herunterzaehlende_ablaufzeit_gilt_als_angenommen() {
    let l = gesperrt("frist-zaehlt", 300).await;
    l.leser.set(40260, &[250]);
    assert_eq!(nach(&l, 121).await.len(), 3);
    assert_eq!(nach(&l, 121).await.len(), 3);
    assert!(!ohne_frist_gemeldet(&l));
}

/// Kontrolle gleich beim Sperren; 0 heißt: keine Frist, nicht weiter nachschreiben.
#[tokio::test]
async fn ohne_frist_steht_der_hinweis_sofort_und_verschwindet_mit_der_sperre() {
    let l = gesperrt("frist-null", 0).await;
    assert!(ohne_frist_gemeldet(&l));
    assert_eq!(nach(&l, 121).await, vec![]);
    dv(&l, true, true, None).await;
    assert!(!ohne_frist_gemeldet(&l), "Sperre zu Ende");
    l.spur.take();
    // Die nächste Sperre prüft neu.
    l.leser.set(40260, &[300]);
    sperre(&l).await;
    l.spur.take();
    assert_eq!(nach(&l, 121).await.len(), 3);
}

/// Abgelehntes Schreiben: melden und nicht weiter nachschreiben.
#[tokio::test]
async fn abgelehnte_ablaufzeit_wird_gleich_gemeldet() {
    let l = lauf("frist-abgelehnt", ablauf_cfg()).await;
    l.leser.set(40260, &[300]);
    l.leser.set(40242, &[8000]);
    l.spur.fail.lock().expect("Sperre").insert("inOutWRteRvrtTms".into(), ("modbus exception 3".into(), Some(3)));
    sperre(&l).await;
    assert!(ohne_frist_gemeldet(&l));
    l.spur.take();
    assert_eq!(nach(&l, 121).await, vec![]);
}

/// Scheitert das Erneuern, wird nach 30 s wiederholt, nicht erst nach 2 min (die Frist im Gerät ist 5 min).
#[tokio::test]
async fn gescheitertes_erneuern_wird_nach_30_s_wiederholt() {
    let l = gesperrt("frist-wiederholt", 300).await;
    l.spur.fail.lock().expect("Sperre").insert("wMaxLimPct".into(), ("modbus exception 4".into(), Some(4)));
    assert_eq!(nach(&l, 121).await.len(), 2, "bricht ab");
    l.spur.fail.lock().expect("Sperre").clear();
    assert_eq!(nach(&l, 20).await, vec![]);
    assert_eq!(nach(&l, 11).await.len(), 3);
    assert_eq!(nach(&l, 60).await, vec![], "danach wieder alle 2 min");
}

/// Zeigt das Gerät den Sperrwert erst beim dritten Lesen, ist die Sperre trotzdem gelungen.
#[tokio::test]
async fn sperre_wartet_auf_ein_traeges_geraet() {
    let mut cfg = seq_cfg();
    cfg["controlWrite"]["wMaxLimEna"]["verify"] = json!(true);
    let l = lauf("traege", cfg).await;
    l.leser.set(40242, &[8000]);
    l.leser.set(40246, &[1]);
    l.leser.alt.lock().expect("Sperre").insert(40246, (2, vec![0]));
    let c = dv(&l, false, false, Some("negative_price_protection")).await;
    assert_eq!(c["dvControl"]["feedExcessDcPv"]["ok"], true, "{c}");
}

/// Das ausgelieferte Fronius-Profil, wie es eine Box lädt; `alt`: so, wie 1.1.1 es liest (`x-`-Schlüssel sind Kommentare).
async fn fronius_sperrfolge(alt: bool) -> Vec<String> {
    fn ohne_x(v: &mut Value) {
        if let Value::Object(m) = v {
            m.retain(|k, _| !k.starts_with("x-"));
            m.values_mut().for_each(ohne_x);
        }
    }
    let name = if alt { "profil-alt" } else { "profil-neu" };
    let dir = std::env::temp_dir().join(format!("dvhub-kern-{}-{name}", std::process::id()));
    std::fs::create_dir_all(dir.join("hersteller")).expect("Ordner");
    let text = include_str!("../../../dvhub/hersteller/fronius.json");
    let mut profil: Value = serde_json::from_str(text).expect("Profil");
    if alt {
        ohne_x(&mut profil);
    }
    std::fs::write(dir.join("hersteller/fronius.json"), profil.to_string()).expect("Profil schreiben");
    std::fs::write(dir.join("config.json"), r#"{"manufacturer":"fronius"}"#).expect("Config schreiben");
    let geladen = dvhub_config::load::load_config_file(dir.join("config.json")).expect("laden");
    assert_eq!(geladen.manufacturer_profile_error, None);
    let mut cfg = geladen.effective_config;
    // Adressen, die sonst der SunSpec-Scan liefert.
    for (punkt, adresse) in [("storCtlMod", 40348), ("outWRte", 40355), ("inOutWRteRvrtTms", 40358)] {
        if let Some(p) = cfg["controlWrite"].get_mut(punkt) {
            p["address"] = json!(adresse);
        }
    }
    let l = lauf(name, cfg).await;
    for a in [40348, 40355, 40358] {
        l.leser.set(a, &[0]);
    }
    dv(&l, false, false, Some("negative_price_protection")).await;
    let _ = std::fs::remove_dir_all(&dir);
    punkte(&l).into_iter().map(|p| p.0).collect()
}

/// Bleibt das neue Profil nach dem Rückweg liegen, schreibt 1.1.1 keine Ablaufzeit (die es nie erneuern würde).
#[tokio::test]
async fn neues_fronius_profil_sperrt_in_1_1_1_ohne_ablaufzeit() {
    assert_eq!(fronius_sperrfolge(true).await, ["storCtlMod", "outWRte"]);
    assert_eq!(fronius_sperrfolge(false).await, ["inOutWRteRvrtTms", "storCtlMod", "outWRte"]);
}
