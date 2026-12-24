//! 5-s-Takt: Nulleinspeise-Deckel und feste Einspeisegrenze als Regelschleife.
//!
//! Fälle nach den Node-Tests @84694cce (`zero-feedin*.test.js`, `feed-in-cap*.test.js`) und Vektoren für
//! `capLoopStep` (`tools/cap-loop-step-vectors.mjs`, 1440 Schritte in 120 Folgen).

mod common;

use common::{Lauf, NOON, events, lauf};
use dvhub_core::Slice;
use dvhub_kern::regeltakt::ControlHooks;
use dvhub_kern::zero_feed_in::cap_loop_step;
use dvhub_record::write::{Action, Kind};
use dvhub_types::Clock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[test]
fn cap_loop_step_wie_node() {
    let data = include_str!("data/cap-loop-step.jsonl");
    let mut n = 0;
    for (i, line) in data.lines().enumerate() {
        let c: Value = serde_json::from_str(line).expect("JSON");
        let mut st = c["before"].as_object().expect("Zustand").clone();
        let inp = &c["input"];
        let out = cap_loop_step(
            &mut st,
            inp.get("exportW"),
            inp.get("importW"),
            inp["limitW"].as_f64().expect("Grenze"),
            inp.get("refW"),
            inp.get("pvW"),
            inp["meterFresh"].as_bool().expect("frisch"),
        );
        assert_eq!(out, c["out"], "Zeile {}: Ausgabe", i + 1);
        assert_eq!(Value::Object(st), c["after"], "Zeile {}: Zustand", i + 1);
        n += 1;
    }
    assert_eq!(n, 1440);
}

fn zfi_cfg(save_restore: bool) -> Value {
    let mut cfg = json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {
            "wMaxLimPct": {"enabled": true, "address": 40242, "scale": 0.01},
            "wMaxLimPctRvrtTms": {"enabled": true, "address": 40244}
        },
        "schedule": {"rules": []},
        "dvControl": {"enabled": true, "zeroFeedIn": {"enabled": true}}
    });
    if save_restore {
        cfg["dvControl"]["zeroFeedIn"]["saveRestore"] = json!(true);
    } else {
        cfg["controlWrite"]["wMaxLimEna"] = json!({"enabled": true, "address": 40246});
    }
    cfg
}

/// C-4: Ein gesicherter Kundenwert steht noch, `saveRestore` ist inzwischen aus: der Takt nimmt ihn im Not-Halt nicht zurück. Der
/// Eintrag bleibt nicht für immer auf „läuft“, sondern wird versucht und angezeigt.
#[tokio::test(start_paused = true)]
async fn ruecknahme_die_der_takt_uebergeht_bleibt_nicht_haengen() {
    let l = lauf("zfi-frist", zfi_cfg(false)).await;
    l.kern.st.lock().await.ctrl["_dvSeqSaved"] = json!({"zfi:wMaxLimPct": 10_000, "zfi:owner": "vorher"});
    l.spur.fail.lock().expect("Sperre").insert("wMaxLimEna".into(), ("Gerät lehnt ab".into(), None));
    l.kern.set_emergency_stop(true, &Default::default()).await;
    let stand = || l.kern.ctx.state.get(Slice::EmergencyStop)["release"]["devices"][0].clone();
    assert_eq!(stand()["state"], "running", "Vorbedingung: wartet auf den Takt");
    let mut gesehen = vec![];
    for _ in 0..60 {
        l.clock.advance(5_000);
        l.kern.zero_feed_in_tick().await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        gesehen.push(stand()["state"].as_str().unwrap_or_default().to_owned());
    }
    assert!(gesehen.contains(&"retrying".to_owned()) && gesehen.last().is_some_and(|s| s == "failed"), "{gesehen:?}");
}

/// Live-Werte: Akku `soc`, Hauslast, Bezug/Einspeisung; Zähler frisch.
fn live(l: &Lauf, soc: f64, load: Option<f64>, import: f64, export: f64) {
    let now = l.clock.now_ms();
    let mut v = json!({"soc": soc, "gridImportW": import, "gridExportW": export, "fieldUpdatedAt": {"soc": now}});
    if let Some(x) = load {
        v["selfConsumptionW"] = json!(x);
        v["fieldUpdatedAt"]["selfConsumptionW"] = json!(now);
    }
    l.victron.set(v);
    l.meter.set(json!({"ok": true, "updatedAt": now}));
}

async fn sperre(l: &Lauf, on: bool) {
    let mut st = l.kern.st.lock().await;
    st.ctrl["_lastDvFeedIn"] = json!(!on);
    st.ctrl["_dvBlockReason"] = if on { json!("negative_price_protection") } else { Value::Null };
}

async fn takt(l: &Lauf) {
    l.kern.zero_feed_in_tick().await;
    l.kern.feed_in_cap_tick().await;
}

fn ops(l: &Lauf) -> Vec<(String, f64, Action)> {
    l.spur.take().into_iter().map(|(p, v, _, a)| (p, (v * 100.0).round() / 100.0, a)).collect()
}

#[tokio::test]
async fn deckel_bei_vollem_akku_regelt_und_steigt_aus() {
    let l = lauf("zfi-soc", zfi_cfg(false)).await;
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    sperre(&l, true).await;
    takt(&l).await;
    assert!(l.spur.take().is_empty(), "erst ab dem zweiten gesperrten Takt");
    l.clock.advance(5_000);
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    takt(&l).await;
    assert_eq!(
        ops(&l),
        vec![
            ("wMaxLimPctRvrtTms".into(), 300.0, Action::ProtectiveLimit),
            ("wMaxLimPct".into(), 20.0, Action::ProtectiveLimit),
            ("wMaxLimEna".into(), 1.0, Action::ProtectiveLimit)
        ]
    );
    assert_eq!(
        events(&l.kern, "zero_feedin_cap_on"),
        vec![json!({"trigger": "soc", "soc": 97, "limitPct": 20, "loadW": 2050, "exportW": 0})]
    );
    // Bezug 400 W statt 50 W → Grenze steigt um 0,7 · 350 W
    l.clock.advance(5_000);
    live(&l, 97.0, Some(2050.0), 400.0, 0.0);
    takt(&l).await;
    assert_eq!(ops(&l), vec![("wMaxLimPct".into(), 22.45, Action::ProtectiveLimit), ("wMaxLimEna".into(), 1.0, Action::ProtectiveLimit)]);
    // 300 W Einspeisung → Grenze sinkt um 0,7 · 350 W
    l.clock.advance(5_000);
    live(&l, 97.0, Some(2050.0), 0.0, 300.0);
    takt(&l).await;
    assert_eq!(ops(&l), vec![("wMaxLimPct".into(), 20.0, Action::ProtectiveLimit), ("wMaxLimEna".into(), 1.0, Action::ProtectiveLimit)]);
    // SoC fällt unter Schwelle − Hysterese → aus
    l.clock.advance(5_000);
    live(&l, 89.0, Some(2050.0), 50.0, 0.0);
    takt(&l).await;
    assert_eq!(ops(&l), vec![("wMaxLimEna".into(), 0.0, Action::ProtectiveLimit)]);
    assert_eq!(events(&l.kern, "zero_feedin_cap_off"), vec![json!({"reason": "soc_recovered", "soc": 89})]);
    let c = l.kern.st.lock().await.ctrl.clone();
    assert_eq!(c["_zfi"]["capActive"], false);
}

#[tokio::test]
async fn deckel_sichert_kundengrenze_und_stellt_zurueck() {
    let l = lauf("zfi-sr", zfi_cfg(true)).await;
    l.leser.set(40242, &[8000]); // Kunde 80 %
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    sperre(&l, true).await;
    takt(&l).await;
    l.clock.advance(5_000);
    takt(&l).await;
    assert_eq!(
        ops(&l),
        vec![("wMaxLimPctRvrtTms".into(), 300.0, Action::ProtectiveLimit), ("wMaxLimPct".into(), 20.0, Action::ProtectiveLimit)]
    );
    assert_eq!(events(&l.kern, "zero_feedin_saved"), vec![json!({"pctRaw": 8000, "enaRaw": null})]);
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(l.dir.join("dv_seq_saved.json")).expect("Datei")).expect("JSON");
    assert_eq!(saved, json!({"zfi:wMaxLimPct": 8000, "zfi:owner": "[null,\"::\",40242,null]"}));
    // gleiche Grenze im nächsten Takt: nicht erneut schreiben (Flash schonen)
    l.clock.advance(5_000);
    live(&l, 97.0, Some(2050.0), 50.0, 0.0);
    takt(&l).await;
    assert!(l.spur.take().is_empty());
    // Sperre weg → Kundengrenze zurück
    sperre(&l, false).await;
    takt(&l).await;
    assert_eq!(l.spur.take(), vec![("wMaxLimPct".into(), 80.0, Kind::Write, Action::AutoRestore)]);
    assert_eq!(events(&l.kern, "zero_feedin_restored"), vec![json!({"pctRaw": 8000, "action": "autoRestore"})]);
    let c = l.kern.st.lock().await.ctrl.clone();
    assert_eq!(c["_dvSeqSaved"], json!({}));
}

#[tokio::test]
async fn deckel_bei_einspeisung_und_ausstieg_ohne_export() {
    let l = lauf("zfi-export", zfi_cfg(false)).await;
    sperre(&l, true).await;
    for _ in 0..3 {
        live(&l, 50.0, None, 0.0, 500.0);
        takt(&l).await;
        l.clock.advance(5_000);
    }
    let o = ops(&l);
    assert_eq!(o[1], ("wMaxLimPct".into(), 1.0, Action::ProtectiveLimit), "Last unbekannt → 1 %");
    assert_eq!(events(&l.kern, "zero_feedin_cap_on")[0]["trigger"], "export");
    // viel Bezug → 100 %, dann 6 Takte ohne Einspeisung → aus
    for _ in 0..6 {
        live(&l, 50.0, None, 20_000.0, 0.0);
        takt(&l).await;
        l.clock.advance(5_000);
    }
    assert_eq!(events(&l.kern, "zero_feedin_cap_off"), vec![json!({"reason": "export_cleared", "soc": 50})]);
}

#[tokio::test]
async fn deckel_im_not_halt_zurueckgenommen() {
    let l = lauf("zfi-halt", zfi_cfg(false)).await;
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    sperre(&l, true).await;
    takt(&l).await;
    l.clock.advance(5_000);
    takt(&l).await;
    l.spur.take();
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["discretionaryWritesPaused"] = json!(true);
        st.ctrl["pausedAt"] = json!(NOON + 5_000);
    }
    takt(&l).await;
    assert_eq!(l.spur.take(), vec![("wMaxLimEna".into(), 0.0, Kind::Neutralize, Action::HaltNeutralize)]);
    assert_eq!(events(&l.kern, "zero_feedin_cap_exit"), vec![json!({"reason": "emergency_stop"})]);
    takt(&l).await;
    assert!(l.spur.take().is_empty(), "nur einmal");
}

#[tokio::test]
async fn schreibfehler_hoechstens_minuetlich_protokolliert() {
    let l = lauf("zfi-err", zfi_cfg(false)).await;
    l.spur.fail.lock().expect("Sperre").insert("wMaxLimPct".into(), ("timeout".into(), None));
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    sperre(&l, true).await;
    for _ in 0..4 {
        takt(&l).await;
        l.clock.advance(5_000);
        live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    }
    assert_eq!(events(&l.kern, "zero_feedin_write_error"), vec![json!({"error": "timeout"})]);
}

struct Grenze(Mutex<Option<f64>>);
impl ControlHooks for Grenze {
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        *self.0.lock().expect("Sperre")
    }
}

#[tokio::test]
async fn feste_einspeisegrenze_regelt_und_hebt_auf() {
    let l = lauf("fic", zfi_cfg(false)).await;
    let g = Arc::new(Grenze(Mutex::new(Some(7000.0))));
    l.kern.set_hooks(g.clone());
    let set = |e: f64| {
        let now = l.clock.now_ms();
        l.victron.set(json!({"gridExportW": e as i64, "gridImportW": 0, "pvTotalW": 12000}));
        l.meter.set(json!({"ok": true, "updatedAt": now}));
    };
    set(9000.0);
    takt(&l).await;
    assert_eq!(
        ops(&l),
        vec![
            ("wMaxLimPctRvrtTms".into(), 300.0, Action::ProtectiveLimit),
            ("wMaxLimPct".into(), 97.9, Action::ProtectiveLimit),
            ("wMaxLimEna".into(), 1.0, Action::ProtectiveLimit)
        ]
    );
    assert_eq!(events(&l.kern, "feed_in_cap_loop_on"), vec![json!({"limitW": 7000, "limitPct": 97.9, "exportW": 9000})]);
    l.clock.advance(5_000);
    set(7500.0);
    takt(&l).await;
    assert_eq!(ops(&l), vec![("wMaxLimPct".into(), 90.8, Action::ProtectiveLimit), ("wMaxLimEna".into(), 1.0, Action::ProtectiveLimit)]);
    // Grenze aufgehoben
    *g.0.lock().expect("Sperre") = None;
    takt(&l).await;
    assert_eq!(ops(&l), vec![("wMaxLimEna".into(), 0.0, Action::AutoRestore)]);
    assert_eq!(events(&l.kern, "feed_in_cap_loop_off"), vec![json!({"reason": "no_limit"})]);
}

#[tokio::test]
async fn feste_grenze_ruht_waehrend_der_sperre() {
    let l = lauf("fic-blocked", zfi_cfg(false)).await;
    l.kern.set_hooks(Arc::new(Grenze(Mutex::new(Some(7000.0)))));
    l.victron.set(json!({"gridExportW": 9000, "gridImportW": 0}));
    l.meter.set(json!({"ok": true, "updatedAt": NOON}));
    sperre(&l, true).await;
    l.kern.feed_in_cap_tick().await;
    assert!(l.spur.take().is_empty());
}

/// Not-Halt mit stehendem Deckel bzw. stehender Grenze: die Rücknahme scheitert zweimal, dann gelingt sie – genau dann ist Schluss.
#[tokio::test(start_paused = true)]
async fn gescheiterte_ruecknahme_der_grenzen_wird_wiederholt() {
    for (name, fest) in [("zfi-wdh", false), ("fic-wdh", true)] {
        let l = lauf(name, zfi_cfg(false)).await;
        if fest {
            l.kern.set_hooks(Arc::new(Grenze(Mutex::new(Some(7000.0)))));
            l.victron.set(json!({"gridExportW": 9000, "gridImportW": 0, "pvTotalW": 12000}));
            l.meter.set(json!({"ok": true, "updatedAt": NOON}));
            takt(&l).await;
        } else {
            live(&l, 97.0, Some(2050.0), 0.0, 0.0);
            sperre(&l, true).await;
            takt(&l).await;
            l.clock.advance(5_000);
            takt(&l).await;
        }
        assert_eq!(l.spur.take().last().map(|w| (w.0.clone(), w.1)), Some(("wMaxLimEna".into(), 1.0)), "{name}: Vorbedingung");
        if !fest {
            // Nur der Deckel: die PV-Sperre selbst hat hier keinen Schreibweg.
            sperre(&l, false).await;
        }
        l.spur.fail.lock().expect("Sperre").insert("wMaxLimEna".into(), ("timeout".into(), None));
        l.kern.set_emergency_stop(true, &dvhub_core::Actor::default()).await;
        takt(&l).await;
        let offen = || l.kern.ctx.state.get(dvhub_core::Slice::EmergencyStop)["release"].clone();
        assert_eq!((l.spur.take().len(), offen()["open"].clone()), (1, json!(true)), "{name}: {}", offen());
        tokio::time::sleep(std::time::Duration::from_millis(5_500)).await;
        assert_eq!(l.spur.take().len(), 1, "{name}: erste Wiederholung");
        l.spur.fail.lock().expect("Sperre").clear();
        tokio::time::sleep(std::time::Duration::from_secs(400)).await;
        takt(&l).await;
        assert_eq!(l.spur.take(), vec![("wMaxLimEna".into(), 0.0, Kind::Neutralize, Action::HaltNeutralize)], "{name}");
        assert_eq!(offen()["open"], false, "{name}: {}", offen());
    }
}

/// Aufgehoben, während die Grenze noch am Gerät steht: der normale Takt führt sie wieder und nimmt sie nach seiner Regel zurück.
#[tokio::test(start_paused = true)]
async fn offene_grenze_nimmt_nach_dem_aufheben_der_takt_zurueck() {
    let l = lauf("zfi-auf", zfi_cfg(false)).await;
    live(&l, 97.0, Some(2050.0), 0.0, 0.0);
    sperre(&l, true).await;
    takt(&l).await;
    l.clock.advance(5_000);
    takt(&l).await;
    sperre(&l, false).await;
    l.spur.fail.lock().expect("Sperre").insert("wMaxLimEna".into(), ("timeout".into(), None));
    l.kern.set_emergency_stop(true, &dvhub_core::Actor::default()).await;
    takt(&l).await;
    l.spur.fail.lock().expect("Sperre").clear();
    l.spur.take();
    l.kern.set_emergency_stop(false, &dvhub_core::Actor::default()).await;
    takt(&l).await;
    assert_eq!(l.spur.take(), vec![("wMaxLimEna".into(), 0.0, Kind::Write, Action::AutoRestore)]);
}
