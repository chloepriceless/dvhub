//! Entlade-Wächter – portiert aus Node @84694cce: `test/setpoint-follow-watchdog.test.js`,
//! `test/setpoint-follow-2704-readback.test.js`, `test/monotone-uhr-setpoint-follow.test.js`, den
//! Optionen-/Puls-Tests aus `test/setpoint-follow-settings.test.js` und den Prüfständen aus
//! `test/setpoint-follow-vendors.test.js` (Herstellerprofile hier als fertige Konfiguration, das Laden der Profile
//! gehört zu `dvhub-config`).

use dvhub_gate::sinks::BoxFut;
use dvhub_watch::setpoint_follow_watchdog::*;
use serde_json::{Value as J, json};
use std::sync::{Arc, Mutex};

const T0: f64 = 1_000_000.0;

fn opts() -> SetpointOptions {
    resolve_setpoint_follow_options(&json!({}))
}

fn stuck() -> Sample {
    Sample {
        setpoint_w: Some(-100.0),
        net_import_w: Some(1800.0),
        battery_w: Some(0.0),
        soc: Some(70.0),
        min_soc_pct: Some(5.0),
        ..Sample::default()
    }
}

fn with(s: &Sample, f: impl FnOnce(&mut Sample)) -> Sample {
    let mut x = s.clone();
    f(&mut x);
    x
}

fn feed_o(
    st: &mut SetpointState,
    from: f64,
    to: f64,
    step: f64,
    o: &SetpointOptions,
    sample: impl Fn(f64) -> Sample,
) -> Vec<(Transition, f64)> {
    let mut out = Vec::new();
    let mut t = from;
    while t <= to {
        let mut s = sample(t);
        s.now_ms = T0 + t;
        if let Some(tr) = evaluate_setpoint_follow(st, &s, o) {
            out.push((tr, t));
        }
        t += step;
    }
    out
}

fn feed(st: &mut SetpointState, from: f64, to: f64, step: f64, sample: impl Fn(f64) -> Sample) -> Vec<(Transition, f64)> {
    feed_o(st, from, to, step, &opts(), sample)
}

fn names(v: &[(Transition, f64)]) -> Vec<Transition> {
    v.iter().map(|x| x.0).collect()
}

use Transition::*;

#[test]
fn netzbezug_trotz_vollem_akku_alarm_nach_der_haltezeit() {
    let o = opts();
    let mut st = SetpointState::default();
    assert!(feed(&mut st, 0.0, o.hold_ms - 1000.0, 1000.0, |_| stuck()).is_empty());
    assert_eq!(feed(&mut st, o.hold_ms, o.hold_ms + 5000.0, 1000.0, |_| stuck()), vec![(Alarm, o.hold_ms)]);
    assert!(st.active);
}

#[test]
fn grosser_einspeise_sollwert_und_fehlalarm_schranken() {
    let o = opts();
    let r = |f: &dyn Fn(&mut Sample)| {
        let mut s = stuck();
        f(&mut s);
        is_refusing_discharge(&s, &o)
    };
    assert_eq!(
        r(&|s| {
            s.setpoint_w = Some(-17700.0);
            s.net_import_w = Some(1400.0)
        }),
        Some(true)
    );
    assert_eq!(r(&|s| s.battery_w = Some(-5000.0)), Some(false));
    assert_eq!(r(&|s| s.setpoint_w = Some(1750.0)), Some(false));
    assert_eq!(
        r(&|s| {
            s.setpoint_w = Some(8000.0);
            s.net_import_w = Some(8100.0);
            s.battery_w = Some(6500.0)
        }),
        Some(false)
    );
    assert_eq!(r(&|s| s.soc = Some(7.0)), Some(false));
    assert_eq!(
        r(&|s| {
            s.soc = Some(12.0);
            s.min_soc_pct = Some(10.0)
        }),
        Some(false)
    );
    assert_eq!(r(&|s| s.max_discharge_w = Some(0.0)), Some(false));
    assert_eq!(
        r(&|s| {
            s.setpoint_w = Some(-6000.0);
            s.net_import_w = Some(-2000.0)
        }),
        Some(false)
    );
    assert_eq!(r(&|s| s.net_import_w = Some(250.0)), Some(false));
    // Halte-Signal und aktive SoC-Grenze.
    assert_eq!(r(&|s| s.hold_reason = Some("eos_grid_hold".into())), Some(false));
    assert_eq!(
        r(&|s| {
            s.soc = Some(12.0);
            s.active_soc_limit_pct = Some(10.0)
        }),
        Some(false)
    );
    assert_eq!(
        r(&|s| {
            s.soc = Some(47.0);
            s.active_soc_limit_pct = Some(45.0)
        }),
        Some(false)
    );
    assert_eq!(r(&|s| s.active_soc_limit_pct = Some(10.0)), Some(true));
    assert_eq!(
        r(&|s| {
            s.soc = Some(12.0);
            s.min_soc_pct = Some(10.0);
            s.active_soc_limit_pct = Some(5.0)
        }),
        Some(false)
    );
}

#[test]
fn fehlende_werte_nicht_beurteilbar_kein_zuruecksetzen() {
    let o = opts();
    assert_eq!(is_refusing_discharge(&with(&stuck(), |s| s.soc = None), &o), None);
    assert_eq!(is_refusing_discharge(&with(&stuck(), |s| s.setpoint_w = None), &o), None);
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, 300_000.0, 1000.0, |_| stuck());
    let since = st.suspect_since;
    feed(&mut st, 301_000.0, 330_000.0, 1000.0, |_| with(&stuck(), |s| s.battery_w = None));
    feed(&mut st, 331_000.0, 340_000.0, 1000.0, |_| stuck());
    assert_eq!(st.suspect_since, since);
}

#[test]
fn kurzer_entlade_zacken_setzt_die_haltezeit_nicht_zurueck() {
    let o = opts();
    let mut st = SetpointState::default();
    let tr = feed(&mut st, 0.0, o.hold_ms + 2000.0, 1000.0, |t| {
        if (200_000.0..215_000.0).contains(&t) {
            with(&stuck(), |s| {
                s.battery_w = Some(-700.0);
                s.net_import_w = Some(1100.0)
            })
        } else {
            stuck()
        }
    });
    assert_eq!(tr, vec![(Alarm, o.hold_ms)]);
}

fn ok_pt() -> Sample {
    with(&stuck(), |s| {
        s.net_import_w = Some(-90.0);
        s.battery_w = Some(-1900.0)
    })
}

#[test]
fn entwarnung_erst_wenn_dauerhaft_zurueck_danach_neuer_alarm() {
    let o = opts();
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 1000.0, |_| stuck());
    let start = o.hold_ms + 1000.0;
    assert!(feed(&mut st, start, start + o.clear_ms - 1000.0, 1000.0, |_| ok_pt()).is_empty());
    assert_eq!(feed(&mut st, start + o.clear_ms, start + o.clear_ms, 1000.0, |_| ok_pt()), vec![(Clear, start + o.clear_ms)]);
    assert!(!st.active);
    let again = start + o.clear_ms + 1000.0;
    assert_eq!(feed(&mut st, again, again + o.hold_ms, 1000.0, |_| stuck()), vec![(Alarm, again + o.hold_ms)]);
}

#[test]
fn erinnerung_solange_es_anhaelt() {
    let o = opts();
    let mut st = SetpointState::default();
    assert_eq!(names(&feed(&mut st, 0.0, o.hold_ms + o.reminder_ms, 10_000.0, |_| stuck())), vec![Alarm, Reminder]);
}

#[test]
fn sollwert_in_worten() {
    assert_eq!(describe_setpoint(-100.0), "kein Netzbezug");
    assert_eq!(describe_setpoint(-17700.0), "Einspeisung mit 17,7 kW");
    assert_eq!(describe_setpoint(8000.0), "höchstens 8,0 kW Netzbezug");
    assert_eq!(describe_setpoint(-1_234_500.0), "Einspeisung mit 1.234,5 kW");
}

fn spike() -> Sample {
    Sample {
        setpoint_w: Some(-100.0),
        net_import_w: Some(1057.0),
        battery_w: Some(4410.0),
        soc: Some(42.0),
        min_soc_pct: Some(5.0),
        ..Sample::default()
    }
}
fn calm() -> Sample {
    Sample {
        setpoint_w: Some(-100.0),
        net_import_w: Some(40.0),
        battery_w: Some(4300.0),
        soc: Some(42.0),
        min_soc_pct: Some(5.0),
        ..Sample::default()
    }
}
fn spikes(t: f64) -> Sample {
    if t % 90_000.0 < 20_000.0 { spike() } else { calm() }
}

#[test]
fn vorfall_0211_kurze_spitzen_summieren_sich_nicht() {
    let o = opts();
    let mut st = SetpointState::default();
    assert!(feed(&mut st, 0.0, o.hold_ms * 3.0, 5000.0, spikes).is_empty());
}

#[test]
fn fenster_mittel_unter_schwelle_kein_alarm_und_90_prozent_meldet() {
    let o = opts();
    let mut st = SetpointState::default();
    let bad = Sample {
        setpoint_w: Some(-100.0),
        net_import_w: Some(450.0),
        battery_w: Some(0.0),
        soc: Some(60.0),
        min_soc_pct: Some(5.0),
        ..Sample::default()
    };
    let ex = Sample { net_import_w: Some(-4000.0), battery_w: Some(-5000.0), ..bad.clone() };
    assert!(feed(&mut st, 0.0, o.hold_ms * 2.0, 5000.0, |t| if t % 100_000.0 < 85_000.0 { bad.clone() } else { ex.clone() }).is_empty());
    let mut st = SetpointState::default();
    let tr = feed(&mut st, 0.0, o.hold_ms + 60_000.0, 5000.0, |t| {
        if t % 100_000.0 < 10_000.0 && t > 0.0 {
            with(&stuck(), |s| {
                s.battery_w = Some(-900.0);
                s.net_import_w = Some(900.0)
            })
        } else {
            stuck()
        }
    });
    assert_eq!(names(&tr), vec![Alarm]);
    assert!(tr[0].1 >= o.hold_ms);
}

#[test]
fn fenster_nach_luecke_zaehlt_vorgeschichte_nicht() {
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, 30_000.0, 5000.0, |_| stuck());
    feed(&mut st, 35_000.0, 35_000.0 + 1_200_000.0, 5000.0, |_| with(&stuck(), |s| s.battery_w = None));
    let start = 40_000.0 + 1_200_000.0;
    assert!(feed(&mut st, start, start + 30_000.0, 5000.0, |_| stuck()).is_empty());
}

#[test]
fn gewolltes_halten_waehrend_alarm_keine_falsche_entwarnung() {
    let o = opts();
    let mut st = SetpointState::default();
    assert_eq!(names(&feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck())), vec![Alarm]);
    let from = o.hold_ms + 5000.0;
    let held = with(&stuck(), |s| s.hold_reason = Some("eos_grid_hold".into()));
    assert!(feed(&mut st, from, from + o.hold_ms, 5000.0, |_| held.clone()).is_empty());
    assert!(st.active);
    let back = from + o.hold_ms + 5000.0;
    assert_eq!(names(&feed(&mut st, back, back + o.clear_ms + 5000.0, 5000.0, |_| ok_pt())), vec![Clear]);
}

#[test]
fn fenster_episode_selbst_muss_hold_ms_dauern() {
    let o = opts();
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| ok_pt());
    let s0 = o.hold_ms + 5000.0;
    assert!(feed(&mut st, s0, s0 + 2.0 * o.hold_ms, 5000.0, |t| if t < s0 + 570_000.0 { stuck() } else { ok_pt() }).is_empty());
    let mut st = SetpointState::default();
    assert!(feed(&mut st, 0.0, o.hold_ms + 60_000.0, 5000.0, |t| if t <= 480_000.0 { stuck() } else { ok_pt() }).is_empty());
}

#[test]
fn seit_zaehlt_ab_beginn_der_episode() {
    let o = opts();
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, 3_600_000.0, 5000.0, spikes);
    let s0 = 3_605_000.0;
    let tr = feed(&mut st, s0, s0 + o.hold_ms + 30_000.0, 5000.0, |_| stuck());
    assert_eq!(names(&tr), vec![Alarm]);
    assert!((T0 + tr[0].1) - st.suspect_since.expect("seit") <= o.hold_ms + 30_000.0);
}

#[test]
fn keine_entwarnung_solange_der_akku_steht() {
    let o = opts();
    // 70 % Bezug hoch, 30 % 100 W.
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck());
    let from = o.hold_ms + 5000.0;
    let tr = feed(&mut st, from, from + 3.0 * o.hold_ms, 5000.0, |t| {
        if (t - from) % 100_000.0 < 70_000.0 { stuck() } else { with(&stuck(), |s| s.net_import_w = Some(100.0)) }
    });
    assert!(!names(&tr).contains(&Clear));
    assert!(st.active);
    // Nacht-Grundlast 200 W.
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck());
    assert!(feed(&mut st, from, from + o.hold_ms, 5000.0, |_| with(&stuck(), |s| s.net_import_w = Some(200.0))).is_empty());
    assert!(st.active);
    // Wolken: 60 % Bezug, 40 % Einspeisung.
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck());
    let tr = feed(&mut st, from, from + 3.0 * o.hold_ms, 5000.0, |t| {
        if (t - from) % 100_000.0 < 60_000.0 { stuck() } else { with(&stuck(), |s| s.net_import_w = Some(-3000.0)) }
    });
    assert!(!names(&tr).contains(&Clear));
}

#[test]
fn lueckengrenze_waechst_mit_langsamem_takt() {
    let o = SetpointOptions { gap_ms: Some(3.0 * 61_000.0), ..opts() };
    let mut st = SetpointState::default();
    let tr = feed_o(&mut st, 0.0, o.hold_ms + 2.0 * 61_000.0, 61_000.0, &o, |_| stuck());
    assert_eq!(names(&tr), vec![Alarm]);
}

#[test]
fn entwarnung_bei_echter_erholung_und_einzelne_spitze_verkuerzt_nicht() {
    let o = opts();
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck());
    let from = o.hold_ms + 5000.0;
    assert_eq!(names(&feed(&mut st, from, from + 2.0 * o.hold_ms, 5000.0, |t| spikes(t - from))), vec![Clear]);
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| ok_pt());
    let t0 = o.hold_ms + 5000.0;
    assert!(feed(&mut st, t0, t0 + 715_000.0, 5000.0, |t| if t == t0 || t >= t0 + 120_000.0 { stuck() } else { ok_pt() }).is_empty());
}

#[test]
fn entwarnung_ueber_fenster_alter_zacken_zaehlt_nicht_als_entladen() {
    let o = opts();
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck());
    let blip = o.hold_ms + 5000.0;
    feed(&mut st, blip, blip, 1000.0, |_| {
        with(&stuck(), |s| {
            s.battery_w = Some(-300.0);
            s.net_import_w = Some(1500.0)
        })
    });
    feed(&mut st, blip + 5000.0, blip + 60_000.0, 5000.0, |_| stuck());
    let r = blip + 65_000.0;
    let charge = with(&stuck(), |s| {
        s.battery_w = Some(2500.0);
        s.net_import_w = Some(50.0)
    });
    let idle = with(&stuck(), |s| {
        s.battery_w = Some(0.0);
        s.net_import_w = Some(100.0)
    });
    let tr = feed(&mut st, r, r + 2.0 * o.hold_ms, 5000.0, |t| if (t - r) % 90_000.0 == 85_000.0 { idle.clone() } else { charge.clone() });
    assert_eq!(names(&tr), vec![Clear]);
    assert_eq!(st.cleared_with_discharge, Some(false));
}

#[test]
fn alarm_dann_halten_mit_belegter_erholung_entwarnt_ohne_alarm_kein_fenster() {
    let o = opts();
    let mut st = SetpointState::default();
    assert_eq!(names(&feed(&mut st, 0.0, o.hold_ms, 5000.0, |_| stuck())), vec![Alarm]);
    let from = o.hold_ms + 5000.0;
    let hold_ok = with(&stuck(), |s| {
        s.setpoint_w = Some(0.0);
        s.net_import_w = Some(40.0);
        s.battery_w = Some(1500.0);
        s.hold_reason = Some("eos_grid_hold".into());
    });
    assert_eq!(names(&feed(&mut st, from, from + o.clear_ms + 10_000.0, 5000.0, |_| hold_ok.clone())), vec![Clear]);
    assert!(!st.active);
    assert_eq!(st.cleared_with_discharge, Some(false));
    let mut st = SetpointState::default();
    feed(&mut st, 0.0, 60_000.0, 5000.0, |_| hold_ok.clone());
    assert!(st.window.is_empty());
}

// ── Optionen ──

#[test]
fn optionen_neuer_und_alter_pfad() {
    let o = opts();
    assert!(o.enabled);
    assert_eq!((o.hold_ms, o.min_import_w), (600_000.0, 300.0));
    assert!(!resolve_setpoint_follow_options(&json!({ "victron": { "setpointWatchdog": { "enabled": false } } })).enabled);
    assert_eq!(resolve_setpoint_follow_options(&json!({ "victron": { "setpointWatchdog": { "holdMs": 300000 } } })).hold_ms, 300_000.0);
    let both = resolve_setpoint_follow_options(&json!({
        "victron": { "setpointWatchdog": { "enabled": false, "holdMs": 300000 } },
        "monitoring": { "setpointWatchdog": { "enabled": true, "holdMinutes": 7 } }
    }));
    assert!(both.enabled);
    assert_eq!(both.hold_ms, 420_000.0);
    let n = resolve_setpoint_follow_options(
        &json!({ "monitoring": { "setpointWatchdog": { "enabled": false, "holdMinutes": 15, "minImportW": 400, "minShortfallW": 700 } } }),
    );
    assert_eq!((n.enabled, n.hold_ms, n.min_import_w, n.min_shortfall_w), (false, 900_000.0, 400.0, 700.0));
    // Ungültig → Standard; leeres Feld ist Number('') = 0 ≥ 0 (Node gleich; die Warnung macht config-model, `dvhub-config`).
    let bad =
        resolve_setpoint_follow_options(&json!({ "monitoring": { "setpointWatchdog": { "holdMinutes": 0.2, "minShortfallW": "abc" } } }));
    assert_eq!((bad.hold_ms, bad.min_shortfall_w), (600_000.0, 500.0));
}

// ── Uptime-Kuma-Puls ──

#[test]
fn puls_bleibt_down_solange_ein_alarm_anliegt() {
    let up = setpoint_follow_heartbeat(&json!({ "victron": { "soc": 50, "setpointFollow": null } }), "DVhub OK", None);
    assert_eq!(up, ("up".into(), "DVhub OK".into()));
    let hb = setpoint_follow_heartbeat(
        &json!({ "victron": { "soc": 50, "setpointFollow": { "active": true, "since": "2026-11-02T10:00:00.000Z" } } }),
        "DVhub OK",
        None,
    );
    assert_eq!(hb.0, "down");
    assert!(hb.1.contains("entlädt nicht"));
    let fr = setpoint_follow_heartbeat(
        &json!({ "victron": { "soc": 50, "freeze": { "active": true, "reasons": ["identical_values"], "since": "x" } } }),
        "DVhub OK",
        None,
    );
    assert_eq!(fr, ("down".into(), "DVhub: Live-Daten eingefroren (identical_values) (seit x) | SOC 50%".into()));
    let mm = setpoint_follow_heartbeat(
        &json!({ "victron": { "soc": 50, "sourceMismatch": { "active": true, "since": "y" } } }),
        "DVhub OK",
        None,
    );
    assert!(mm.1.contains("widersprüchlich"));
    assert_eq!(
        setpoint_follow_heartbeat(&json!({ "victron": { "soc": 50, "freezeSuspect": { "active": true } } }), "DVhub OK", None).0,
        "up"
    );
    let st = json!({ "victron": { "soc": 50, "setpointFollow": { "active": true, "since": "x" }, "sourceMismatch": { "active": true, "since": "y" } } });
    let hb = setpoint_follow_heartbeat(&st, "ok", Some("setpointFollow"));
    assert_eq!(hb.0, "down");
    assert!(!hb.1.contains("entlädt nicht"));
    let only = setpoint_follow_heartbeat(
        &json!({ "victron": { "soc": 50, "freeze": { "active": true } } }),
        "DVhub: Live-Daten wieder aktuell",
        Some("freeze"),
    );
    assert_eq!(only, ("up".into(), "DVhub: Live-Daten wieder aktuell".into()));
}

// ── Entlade-Sperre / Halte-Signal (rein) ──

#[test]
fn known_discharge_cap_eigener_schreibwert_nur_frisch() {
    let st = json!({ "victron": { "maxDischargeW": null }, "schedule": { "lastWrite": { "maxDischargeW": { "value": 0, "source": "api", "at": T0 } } } });
    assert_eq!(known_discharge_cap_w(&st, &json!({}), T0 + 60_000.0, None, None, Marks::OFF), Some(0.0));
    assert_eq!(known_discharge_cap_w(&st, &json!({}), T0 + 3.0 * 3_600_000.0, None, None, Marks::OFF), None);
}

#[test]
fn halte_signal_frischegrenze_waechst_mit_langsamem_takt() {
    let st = json!({ "ctrl": { "eosGridHold": { "at": T0, "known": true, "valueW": 0 } } });
    let m = Marks::OFF;
    assert_eq!(active_discharge_hold(&st, T0 + 200_000.0, &json!({}), m), None);
    assert_eq!(active_discharge_hold(&st, T0 + HOLD_SIGNAL_MAX_AGE_MS, &json!({}), m), Some("eos_grid_hold"));
    let slow = json!({ "schedule": { "evaluateMs": 300000 } });
    assert_eq!(active_discharge_hold(&st, T0 + 200_000.0, &slow, m), Some("eos_grid_hold"));
    assert_eq!(active_discharge_hold(&st, T0 + 901_000.0, &slow, m), None);
    let other = json!({ "schedule": { "active": { "gridSetpointW": { "value": 0, "source": "eos_grid_hold", "at": T0 } } } });
    assert_eq!(active_discharge_hold(&other, T0, &json!({}), m), None);
    assert_eq!(active_discharge_hold(&json!({ "ctrl": { "eosGridHold": { "at": T0, "known": false } } }), T0, &json!({}), m), None);
    let clamped = json!({ "ctrl": {
        "eosGridHold": { "at": T0, "known": true, "valueW": 14700 },
        "_peakShaving": { "clamp": { "requestedW": 14700, "valueW": 9700, "mode": "target", "source": "eos_grid_hold", "at": T0 } }
    } });
    assert_eq!(active_discharge_hold(&clamped, T0, &json!({}), m), None);
}

#[test]
fn known_discharge_cap_eindeutige_0_aus_2720_mehrdeutige_aus_2704_nur_mit_eigenem_write() {
    let st = |own: bool| {
        json!({
            "victron": { "maxDischargeW": 0, "errors": {}, "fieldUpdatedAt": { "maxDischargeW": T0 } },
            "schedule": { "lastWrite": if own { json!({ "maxDischargeW": { "value": 0, "source": "api", "at": T0 - 3.0 * 3_600_000.0 } }) } else { json!({}) } },
        })
    };
    let p2720 = json!({ "points": { "maxDischargeW": { "address": 2720, "quantity": 2, "readType": "int32" } } });
    let p2704 = json!({ "points": { "maxDischargeW": { "address": 2704 } } });
    let k = |s: &J, c: &J| known_discharge_cap_w(s, c, T0, None, None, Marks::OFF);
    assert_eq!(k(&st(false), &p2720), Some(0.0));
    assert_eq!(k(&st(false), &p2704), None);
    assert_eq!(k(&st(true), &p2704), Some(0.0));
    // 2720 mit quantity 1: nur das obere Wort, nicht eindeutig.
    assert_eq!(k(&st(false), &json!({ "points": { "maxDischargeW": { "address": 2720, "quantity": 1, "signed": true } } })), None);
}

#[test]
fn known_discharge_cap_neuere_rueckle_sung_gewinnt() {
    let now = T0 + 120_000.0;
    let cfg = json!({ "points": { "maxDischargeW": { "address": 2720, "quantity": 2, "readType": "int32" } } });
    let st = |at: f64| json!({ "victron": { "maxDischargeW": -1, "errors": {}, "fieldUpdatedAt": { "maxDischargeW": at } }, "schedule": { "lastWrite": {} } });
    let own = CapRead { value: Some(0.0), at: now - 60_000.0, mono: None, error: None, ambiguous_zero: false };
    assert_eq!(known_discharge_cap_w(&st(now - 5000.0), &cfg, now, Some(&own), None, Marks::OFF), Some(-1.0));
    assert_eq!(known_discharge_cap_w(&st(now - 80_000.0), &cfg, now, Some(&own), None, Marks::OFF), Some(0.0));
    let st2704 = json!({ "victron": { "maxDischargeW": 0, "errors": {}, "fieldUpdatedAt": { "maxDischargeW": now - 1000.0 } }, "schedule": { "lastWrite": {} } });
    let own1 = CapRead { value: Some(-1.0), ..own };
    assert_eq!(
        known_discharge_cap_w(&st2704, &json!({ "points": { "maxDischargeW": { "address": 2704 } } }), now, Some(&own1), None, Marks::OFF),
        Some(-1.0)
    );
}

#[test]
fn rohwert_2704_dekodieren() {
    let conf = json!({ "scale": 10, "offset": 0, "rawSentinels": [0], "rawSentinelMap": { "-1": 32767 } });
    assert_eq!(decode_max_discharge_raw(32767.0, &conf), Some(-1.0));
    assert_eq!(decode_max_discharge_raw(0.0, &conf), Some(0.0));
    assert_eq!(decode_max_discharge_raw(65535.0, &conf), Some(-1.0));
    assert_eq!(decode_max_discharge_raw(50.0, &conf), Some(500.0));
}

// ── Dienst (tick) ──

#[derive(Default)]
struct Env {
    logs: Mutex<Vec<(String, J)>>,
    sent: Mutex<Vec<J>>,
    alerts: Mutex<Vec<String>>,
}
impl SetpointEnv for Env {
    fn push_log(&self, e: &str, d: J, _l: &str) {
        self.logs.lock().expect("l").push((e.into(), d));
    }
    fn notify(&self, m: J) {
        self.sent.lock().expect("l").push(m);
    }
    fn alert_push(&self, s: &str, _m: &str, _o: Option<J>) {
        self.alerts.lock().expect("l").push(s.into());
    }
}
impl Env {
    fn sent(&self) -> Vec<J> {
        self.sent.lock().expect("l").clone()
    }
}

type Regs = Box<dyn Fn(u16) -> Result<Vec<f64>, String> + Send + Sync>;
struct Fake {
    mqtt: bool,
    regs: Regs,
    point: Option<Box<dyn Fn(&str) -> Option<J> + Send + Sync>>,
    reads: Mutex<Vec<MbRead>>,
    mqtt_reads: Mutex<Vec<String>>,
}
impl Fake {
    fn modbus(regs: impl Fn(u16) -> Result<Vec<f64>, String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { mqtt: false, regs: Box::new(regs), point: None, reads: Mutex::default(), mqtt_reads: Mutex::default() })
    }
    fn mqtt(point: Option<Box<dyn Fn(&str) -> Option<J> + Send + Sync>>) -> Arc<Self> {
        Arc::new(Self { mqtt: true, regs: Box::new(|_| Err("x".into())), point, reads: Mutex::default(), mqtt_reads: Mutex::default() })
    }
    fn reads(&self) -> Vec<MbRead> {
        self.reads.lock().expect("l").clone()
    }
}
impl CapTransport for Fake {
    fn is_mqtt(&self) -> bool {
        self.mqtt
    }
    fn read_point<'a>(&'a self, point: &'a str) -> BoxFut<'a, Result<Option<J>, String>> {
        self.mqtt_reads.lock().expect("l").push(point.into());
        let r = match &self.point {
            Some(f) => Ok(f(point)),
            None => Err(format!("MQTT-Wert nicht verfügbar oder veraltet für: {point}")),
        };
        Box::pin(async move { r })
    }
    fn mb_request<'a>(&'a self, req: MbRead) -> BoxFut<'a, Result<Vec<f64>, String>> {
        let r = (self.regs)(req.address);
        self.reads.lock().expect("l").push(req);
        Box::pin(async move { r })
    }
}

fn base_state() -> J {
    json!({
        "meter": { "ok": true },
        "victron": { "gridSetpointW": -100, "gridImportW": 1800, "gridExportW": 0, "batteryPowerW": 0, "soc": 70, "minSocPct": 5 },
    })
}

fn stamp(state: &mut J, now: f64) {
    state["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now });
}

async fn tick(wd: &mut SetpointFollowWatchdog, state: &mut J, cfg: &J, t: TickTime, env: &Env) -> Option<bool> {
    let (a, plan) = wd.tick(state, cfg, t, env);
    if let Some(p) = plan {
        wd.cap_read_done(p.run().await);
    }
    a
}

/// Node-Prüfstand: alle 5 s stempeln und takten, Wanduhr allein.
async fn run(wd: &mut SetpointFollowWatchdog, state: &mut J, cfg: &J, env: &Env, from: f64, to: f64, step: f64) {
    let mut t = from;
    while t <= to {
        stamp(state, T0 + t);
        tick(wd, state, cfg, TickTime::wall_only(T0 + t), env).await;
        t += step;
    }
}

#[tokio::test]
async fn poll_pfad_push_bei_alarm_und_entwarnung_status_im_live_state() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(None);
    run(&mut wd, &mut st, &json!({}), &env, 0.0, o.hold_ms, 5000.0).await;
    let sent = env.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["event"], "setpoint_not_followed");
    let body = sent[0]["body"].as_str().expect("body");
    assert!(body.contains("1,8 kW aus dem Netz") && body.contains("70 %") && body.contains("Seit 10 Minuten"), "{body}");
    assert_eq!(st["victron"]["setpointFollow"]["active"], true);
    assert_eq!(env.logs.lock().expect("l")[0].0, "setpoint_not_followed");
    st["victron"]["gridImportW"] = json!(0);
    st["victron"]["gridExportW"] = json!(90);
    st["victron"]["batteryPowerW"] = json!(-1900);
    run(&mut wd, &mut st, &json!({}), &env, o.hold_ms + 5000.0, o.hold_ms + o.clear_ms + 10_000.0, 5000.0).await;
    let sent = env.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["event"], "setpoint_followed_again");
    assert_eq!(sent[1]["title"], "DVhub: Speicher entlädt wieder");
    assert_eq!(st["victron"]["setpointFollow"], J::Null);
    let logs = env.logs.lock().expect("l");
    let cleared = logs.iter().find(|l| l.0 == "setpoint_followed_again").expect("Entwarnung");
    assert_eq!(cleared.1["netImportW"], 1800);
    assert!(cleared.1["sharePct"].is_number() && cleared.1["avgImportW"].is_number());
    assert_eq!(*env.alerts.lock().expect("l"), vec!["down".to_string(), "up".to_string()]);
}

#[tokio::test]
async fn entwarnung_nach_reinem_laden_neutraler_text() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(None);
    run(&mut wd, &mut st, &json!({}), &env, 0.0, o.hold_ms, 5000.0).await;
    st["victron"]["gridImportW"] = json!(50);
    st["victron"]["batteryPowerW"] = json!(2500);
    run(&mut wd, &mut st, &json!({}), &env, o.hold_ms + 5000.0, o.hold_ms + o.clear_ms + 10_000.0, 5000.0).await;
    let sent = env.sent();
    assert_eq!(sent.len(), 2);
    let text = format!("{}{}", sent[1]["title"], sent[1]["body"]);
    assert!(!text.contains("entlädt wieder") && !text.contains("folgt dem Sollwert wieder"));
}

#[tokio::test]
async fn abgeschaltet_eingefroren_veraltet_keine_meldung() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    st["victron"]["freeze"] = json!({ "active": true });
    let mut wd = SetpointFollowWatchdog::new(None);
    run(&mut wd, &mut st, &json!({}), &env, 0.0, o.hold_ms * 2.0, 5000.0).await;
    st["victron"]["freeze"] = J::Null;
    let off = json!({ "victron": { "setpointWatchdog": { "enabled": false } } });
    run(&mut wd, &mut st, &off, &env, o.hold_ms * 3.0, o.hold_ms * 5.0, 5000.0).await;
    // Zähler ausgefallen (meter.ok = false).
    let mut st2 = base_state();
    st2["meter"]["ok"] = json!(false);
    run(&mut wd, &mut st2, &json!({}), &env, 0.0, o.hold_ms * 2.0, 5000.0).await;
    // Nur-Lesen.
    let mut ro = SetpointFollowWatchdog::new(None).with_read_only(true);
    let mut st3 = base_state();
    run(&mut ro, &mut st3, &json!({}), &env, 0.0, o.hold_ms * 2.0, 5000.0).await;
    assert!(env.sent().is_empty());
    // Akku-Wert wird nie wieder gelesen.
    let mut st4 = base_state();
    stamp(&mut st4, T0);
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms * 2.0 {
        st4["victron"]["fieldUpdatedAt"]["gridSetpointW"] = json!(T0 + t);
        st4["victron"]["fieldUpdatedAt"]["soc"] = json!(T0 + t);
        tick(&mut wd, &mut st4, &json!({}), TickTime::wall_only(T0 + t), &env).await;
        t += 5000.0;
    }
    assert!(env.sent().is_empty());
}

async fn run_incident(hold_source: &str, soc_limit: Option<f64>) -> usize {
    let o = opts();
    let env = Env::default();
    let mut st = json!({ "meter": { "ok": true }, "victron": { "gridExportW": 0, "minSocPct": 5 }, "schedule": { "active": {} } });
    if let Some(l) = soc_limit {
        st["victron"]["activeSocLimitPct"] = json!(l);
    }
    let pts = [(-100.0, 598.0, 1196.0, 10.0), (5069.0, 5787.0, 337.0, 10.0)];
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms * 2.0 {
        let now = T0 + t;
        let (sp, imp, bat, soc) = pts[((t / 5000.0) as usize) % 2];
        st["schedule"]["active"]["gridSetpointW"] = json!({ "value": sp, "source": hold_source, "at": now });
        st["ctrl"] = if hold_source == "eos_grid_hold" {
            json!({ "eosGridHold": { "at": now, "known": true, "valueW": f64::max(0.0, sp) } })
        } else {
            json!({})
        };
        let v = &mut st["victron"];
        v["gridSetpointW"] = json!(sp);
        v["gridImportW"] = json!(imp);
        v["batteryPowerW"] = json!(bat);
        v["soc"] = json!(soc);
        v["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now });
        if soc_limit.is_some() {
            v["fieldUpdatedAt"]["activeSocLimitPct"] = json!(now);
        }
        tick(&mut wd, &mut st, &json!({}), TickTime::wall_only(now), &env).await;
        t += 5000.0;
    }
    env.sent().len()
}

#[tokio::test]
async fn vorfall_3110_halten_und_soc_grenze_entschuldigen() {
    assert_eq!(run_incident("forecast_optimizer", None).await, 1, "Nachweis des Bildes");
    assert_eq!(run_incident("eos_grid_hold", None).await, 0);
    assert_eq!(run_incident("default", Some(10.0)).await, 0);
}

#[tokio::test]
async fn echter_ausfall_und_veraltete_entschuldigungen() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    st["victron"]["activeSocLimitPct"] = json!(10);
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms {
        let now = T0 + t;
        st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "activeSocLimitPct": now });
        tick(&mut wd, &mut st, &json!({}), TickTime::wall_only(now), &env).await;
        t += 5000.0;
    }
    assert_eq!(env.sent().len(), 1);
    // Veraltetes Halte-Signal, veraltete SoC-Grenze 80 %.
    let env = Env::default();
    let mut st = base_state();
    st["victron"]["activeSocLimitPct"] = json!(80);
    st["ctrl"] = json!({ "eosGridHold": { "at": T0 - 3.0 * 3_600_000.0, "known": true, "valueW": 0 } });
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms {
        let now = T0 + t;
        st["victron"]["fieldUpdatedAt"] =
            json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "activeSocLimitPct": T0 - 3_600_000.0 });
        tick(&mut wd, &mut st, &json!({}), TickTime::wall_only(now), &env).await;
        t += 5000.0;
    }
    assert_eq!(env.sent().len(), 1);
}

async fn run_readback_zero(own_zero: bool, cfg: J) -> usize {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    st["victron"]["maxDischargeW"] = json!(0);
    st["victron"]["errors"] = json!({});
    st["schedule"] = json!({ "active": {}, "lastWrite": if own_zero { json!({ "maxDischargeW": { "value": 0, "source": "api", "at": T0 - 3.0 * 3_600_000.0 } }) } else { json!({}) } });
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms * 2.0 {
        let now = T0 + t;
        st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "maxDischargeW": now });
        tick(&mut wd, &mut st, &cfg, TickTime::wall_only(now), &env).await;
        t += 5000.0;
    }
    env.sent().len()
}

#[tokio::test]
async fn ruecklesung_2704_null_mit_und_ohne_eigene_sperre() {
    assert_eq!(run_readback_zero(true, json!({})).await, 0);
    assert_eq!(run_readback_zero(false, json!({})).await, 1);
    let off = json!({ "enabled": false });
    assert_eq!(run_readback_zero(false, json!({ "points": { "maxDischargeW": { "address": 2720, "quantity": 2, "readType": "int32" } }, "controlWrite": { "maxDischargeW": off } })).await, 0);
    assert_eq!(
        run_readback_zero(false, json!({ "points": { "maxDischargeW": { "address": 2704 } }, "controlWrite": { "maxDischargeW": off } }))
            .await,
        1
    );
    assert_eq!(run_readback_zero(false, json!({ "points": { "maxDischargeW": { "address": 2720, "quantity": 1, "signed": true } }, "controlWrite": { "maxDischargeW": off } })).await, 1);
}

#[tokio::test]
async fn eigener_schreibwert_ohne_ruecklesung_zaehlt_nur_befristet() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    st["victron"]["maxDischargeW"] = J::Null;
    st["schedule"] =
        json!({ "active": {}, "lastWrite": { "maxDischargeW": { "value": 0, "source": "api", "at": T0 - 3.0 * 3_600_000.0 } } });
    let mut wd = SetpointFollowWatchdog::new(None);
    run(&mut wd, &mut st, &json!({}), &env, 0.0, o.hold_ms + 10_000.0, 5000.0).await;
    assert_eq!(env.sent().len(), 1);
}

#[tokio::test]
async fn langsamer_auswertungstakt_haelt_das_halte_signal() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    st["ctrl"] = json!({});
    let cfg = json!({ "schedule": { "evaluateMs": 300000 } });
    let mut wd = SetpointFollowWatchdog::new(None);
    let mut t = 0.0;
    while t <= o.hold_ms * 2.0 {
        let now = T0 + t;
        if t % 300_000.0 == 0.0 {
            st["ctrl"]["eosGridHold"] = json!({ "at": now, "known": true, "valueW": 0 });
        }
        stamp(&mut st, now);
        tick(&mut wd, &mut st, &cfg, TickTime::wall_only(now), &env).await;
        assert!(wd.state().window.is_empty(), "t={t}");
        t += 5000.0;
    }
    assert!(env.sent().is_empty());
}

#[tokio::test]
async fn langsamer_poll_takt_lueckengrenze_aus_der_konfiguration() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(None);
    run(&mut wd, &mut st, &json!({ "meterPollMs": 60000 }), &env, 0.0, o.hold_ms + 3.0 * 61_000.0, 61_000.0).await;
    assert_eq!(env.sent().len(), 1);
}

// ── Eigene Rücklesung 2720/2704 (setpoint-follow-2704-readback.test.js) ──

fn cfg_2704() -> J {
    json!({
        "victron": { "host": "192.0.2.10", "port": 502, "unitId": 100 },
        "controlWrite": { "maxDischargeW": {
            "enabled": true, "fc": 6, "address": 2704, "writeType": "int16", "signed": true, "scale": 10, "offset": 0,
            "rawSentinels": [0], "rawSentinelMap": { "-1": 32767 }, "host": "192.0.2.10", "port": 502, "unitId": 100
        } }
    })
}

fn regs(r2720: Result<Vec<f64>, String>, r2704: Result<Vec<f64>, String>) -> impl Fn(u16) -> Result<Vec<f64>, String> + Send + Sync {
    move |a| match a {
        2720 => r2720.clone(),
        2704 => r2704.clone(),
        _ => Err("modbus exception 2".into()),
    }
}

struct Rig {
    st: J,
    wd: SetpointFollowWatchdog,
    env: Env,
    fake: Arc<Fake>,
    cfg: J,
}

fn rig(fake: Arc<Fake>, own_write: Option<J>) -> Rig {
    let mut st = base_state();
    st["victron"]["maxDischargeW"] = J::Null;
    st["schedule"] = json!({ "active": {}, "lastWrite": own_write.map_or(json!({}), |w| json!({ "maxDischargeW": w })) });
    st["ctrl"] = json!({});
    let wd = SetpointFollowWatchdog::new(Some(fake.clone() as Arc<dyn CapTransport>));
    Rig { st, wd, env: Env::default(), fake, cfg: cfg_2704() }
}

impl Rig {
    async fn run(&mut self, to: f64) {
        run(&mut self.wd, &mut self.st, &self.cfg, &self.env, 0.0, to, 5000.0).await;
    }
}

#[tokio::test]
async fn sperre_an_der_gx_2720_null_wird_gelesen_kein_alarm_gedrosselt() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![0.0, 0.0]), Ok(vec![0.0]))), None);
    r.run(o.hold_ms * 2.0).await;
    assert!(r.env.sent().is_empty());
    let reads = r.fake.reads();
    assert!(!reads.is_empty() && reads.iter().all(|x| x.address == 2720 && x.fc == 3 && x.quantity == 2));
    assert!(reads.len() <= ((o.hold_ms * 2.0) / 30_000.0).ceil() as usize + 1, "{} Lesevorgänge", reads.len());
    assert_eq!(reads[0].host, json!("192.0.2.10"));
    assert_eq!(reads[0].unit_id, json!(100));
}

#[tokio::test]
async fn kleiner_deckel_sperrt_unbegrenzt_meldet() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![0.0, 100.0]), Ok(vec![10.0]))), None);
    r.run(o.hold_ms * 2.0).await;
    assert!(r.env.sent().is_empty());
    let mut r = rig(Fake::modbus(regs(Ok(vec![0.0, 32767.0]), Ok(vec![32767.0]))), None);
    r.run(o.hold_ms + 30_000.0).await;
    assert_eq!(r.env.sent().len(), 1);
}

#[tokio::test]
async fn nichts_auffaelliges_liest_nicht() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![0.0, 0.0]), Ok(vec![0.0]))), None);
    r.st["victron"]["gridImportW"] = json!(0);
    r.st["victron"]["gridExportW"] = json!(90);
    r.st["victron"]["batteryPowerW"] = json!(-1900);
    r.run(o.hold_ms).await;
    assert!(r.fake.reads().is_empty());
}

#[tokio::test]
async fn werkseinstellung_minus_1_kein_freibrief() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![65535.0, 65535.0]), Ok(vec![0.0]))), None);
    r.run(o.hold_ms + 30_000.0).await;
    assert_eq!(r.env.sent().len(), 1);
}

#[tokio::test]
async fn alte_gx_ohne_2720_null_zaehlt_nur_mit_eigenem_write() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Err("modbus exception 2".into()), Ok(vec![0.0]))), None);
    r.run(o.hold_ms + 30_000.0).await;
    assert_eq!(r.env.sent().len(), 1, "mehrdeutig");
    let own = json!({ "value": 0, "source": "api", "at": T0 - 3.0 * 3_600_000.0 });
    let mut r = rig(Fake::modbus(regs(Err("modbus exception 2".into()), Ok(vec![0.0]))), Some(own));
    r.run(o.hold_ms * 2.0).await;
    assert!(r.env.sent().is_empty(), "eigene Sperre bestätigt");
    // Nach Ausnahme 2 nur noch 2704.
    let a: Vec<u16> = r.fake.reads().iter().map(|x| x.address).collect();
    assert_eq!(a.iter().filter(|x| **x == 2720).count(), 1, "{a:?}");
}

#[tokio::test]
async fn spitze_dann_langes_halten_kein_dauerlesen() {
    let o = opts();
    for r27 in [Ok(vec![65535.0, 65535.0]), Err("modbus exception 2".to_string())] {
        let mut r = rig(Fake::modbus(regs(r27.clone(), Ok(vec![0.0]))), None);
        stamp(&mut r.st, T0);
        tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(T0), &r.env).await;
        r.st["victron"]["soc"] = json!(6);
        let mut t = 5000.0;
        while t <= 2.0 * 3_600_000.0 {
            stamp(&mut r.st, T0 + t);
            tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(T0 + t), &r.env).await;
            t += 5000.0;
        }
        let limit = (o.hold_ms / 30_000.0).ceil() as usize + 1;
        let limit = if r27.is_err() { 2 * limit } else { limit };
        assert!(r.fake.reads().len() <= limit, "{} Lesevorgänge in 2 h", r.fake.reads().len());
    }
}

#[tokio::test]
async fn timeout_auf_2720_schaltet_nicht_dauerhaft_um() {
    let o = opts();
    let n = Arc::new(Mutex::new(0));
    let n2 = n.clone();
    let fake = Fake::modbus(move |a| match a {
        2720 => {
            let mut k = n2.lock().expect("l");
            *k += 1;
            if *k == 1 { Err("modbus timeout".into()) } else { Ok(vec![0.0, 0.0]) }
        }
        _ => Ok(vec![0.0]),
    });
    let mut r = rig(fake, None);
    r.run(o.hold_ms * 2.0).await;
    assert!(r.env.sent().is_empty());
    assert!(r.fake.reads().iter().filter(|x| x.address == 2720).count() >= 2);
}

#[tokio::test]
async fn eindeutiges_minus_1_sticht_alte_eigene_null_aus() {
    let o = opts();
    let own = json!({ "value": 0, "source": "peak_shaving_restore", "at": T0 - 3.0 * 3_600_000.0 });
    let mut r = rig(Fake::modbus(regs(Ok(vec![65535.0, 65535.0]), Ok(vec![0.0]))), Some(own));
    r.st["victron"]["maxDischargeW"] = json!(0);
    r.st["victron"]["errors"] = json!({});
    let mut t = 0.0;
    while t <= o.hold_ms + 60_000.0 {
        let now = T0 + t;
        r.st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "maxDischargeW": now });
        tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(now), &r.env).await;
        t += 5000.0;
    }
    assert_eq!(r.env.sent().len(), 1);
}

#[tokio::test]
async fn leere_antwort_ist_lesefehler() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![]), Ok(vec![]))), None);
    r.run(o.hold_ms + 30_000.0).await;
    assert_eq!(r.env.sent().len(), 1);
}

#[tokio::test]
async fn peak_shaving_2704_null_ohne_eigenen_write_unauffaellig_kein_dauerlesen() {
    let mut r = rig(Fake::modbus(regs(Ok(vec![65535.0, 65535.0]), Ok(vec![0.0]))), None);
    for (k, v) in [
        ("gridImportW", json!(0)),
        ("gridExportW", json!(90)),
        ("batteryPowerW", json!(-1900)),
        ("maxDischargeW", json!(0)),
        ("errors", json!({})),
    ] {
        r.st["victron"][k] = v;
    }
    let mut t = 0.0;
    while t <= 2.0 * 3_600_000.0 {
        let now = T0 + t;
        r.st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "maxDischargeW": now });
        tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(now), &r.env).await;
        t += 5000.0;
    }
    assert!(r.fake.reads().is_empty());
}

// ── Hersteller (setpoint-follow-vendors.test.js, Profile als fertige Konfiguration) ──

fn mqtt_cfg(extra: J) -> J {
    let mut c = json!({ "manufacturer": "bridge-mqtt", "victron": { "host": "192.0.2.10", "transport": "mqtt" },
        "controlWrite": { "maxDischargeW": { "enabled": true } } });
    if let (Some(c), Some(e)) = (c.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            c.insert(k.clone(), v.clone());
        }
    }
    c
}

#[tokio::test]
async fn mqtt_bruecke_ausfall_gemeldet_null_entschuldigt_nicht_lesbar_urteilt_ohne() {
    let o = opts();
    let pt = |v: J| Some(Box::new(move |_: &str| Some(v.clone())) as Box<dyn Fn(&str) -> Option<J> + Send + Sync>);
    for (point, want) in [(pt(json!(-1)), 1usize), (pt(json!(0)), 0), (None, 1)] {
        let fake = Fake::mqtt(point);
        let mut r = rig(fake, None);
        r.cfg = mqtt_cfg(json!({}));
        r.run(if want == 0 { o.hold_ms * 2.0 } else { o.hold_ms + 30_000.0 }).await;
        assert_eq!(r.env.sent().len(), want);
        let mr = r.fake.mqtt_reads.lock().expect("l").clone();
        assert!(!mr.is_empty() && mr.iter().all(|n| n == "maxDischargeW"));
        assert!(r.fake.reads().is_empty(), "kein Modbus");
    }
}

#[tokio::test]
async fn mqtt_ohne_mindest_soc_gilt_dvhubs_untergrenze() {
    let o = opts();
    for (soc, want) in [(18, 0usize), (60, 1)] {
        let fake = Fake::mqtt(Some(Box::new(|_: &str| Some(json!(-1)))));
        let mut r = rig(fake, None);
        r.cfg = mqtt_cfg(json!({ "optimizer": { "hardFloorSocPct": 20 } }));
        r.st["victron"]["soc"] = json!(soc);
        r.st["victron"].as_object_mut().expect("v").remove("minSocPct");
        r.run(if want == 0 { o.hold_ms * 2.0 } else { o.hold_ms + 30_000.0 }).await;
        assert_eq!(r.env.sent().len(), want, "soc {soc}");
    }
}

#[tokio::test]
async fn ohne_sollwert_im_profil_ruht_der_waechter() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![0.0, 0.0]), Ok(vec![0.0]))), None);
    r.cfg["manufacturer"] = json!("fronius");
    let mut t = 0.0;
    while t <= o.hold_ms * 3.0 {
        let now = T0 + t;
        // Profil pollt den Sollwert nicht: kein Stempel.
        r.st["victron"]["fieldUpdatedAt"] = json!({ "batteryPowerW": now, "soc": now });
        tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(now), &r.env).await;
        t += 5000.0;
    }
    assert!(r.env.sent().is_empty());
    assert!(r.fake.reads().is_empty());
    assert_eq!(r.st["victron"]["setpointFollow"], J::Null);
}

#[tokio::test]
async fn fremdes_modbus_geraet_liest_nie_2720_und_poll_null_ist_eindeutig() {
    let o = opts();
    let fake = Fake::modbus(|a| if a == 40400 { Ok(vec![32767.0]) } else { Ok(vec![0.0, 0.0]) });
    let mut r = rig(fake, None);
    r.cfg = json!({ "manufacturer": "fronius", "victron": { "host": "192.0.2.10" },
        "controlWrite": { "maxDischargeW": { "enabled": true, "fc": 6, "address": 40400, "scale": 1, "offset": 0, "host": "192.0.2.10", "port": 502, "unitId": 1 } } });
    r.run(o.hold_ms + 30_000.0).await;
    let a: Vec<u16> = r.fake.reads().iter().map(|x| x.address).collect();
    assert!(!a.is_empty() && a.iter().all(|x| *x == 40400), "{a:?}");
    // Poll-Punkt-0 eines fremden Geräts ist eindeutig.
    let mut r = rig(Fake::modbus(|_| Err("x".into())), None);
    r.cfg = json!({ "manufacturer": "fronius", "victron": { "host": "192.0.2.10" }, "points": { "maxDischargeW": { "enabled": true, "address": 40400 } } });
    r.st["victron"]["maxDischargeW"] = json!(0);
    r.st["victron"]["errors"] = json!({});
    let mut t = 0.0;
    while t <= o.hold_ms * 2.0 {
        let now = T0 + t;
        r.st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": now, "batteryPowerW": now, "soc": now, "maxDischargeW": now });
        tick(&mut r.wd, &mut r.st, &r.cfg, TickTime::wall_only(now), &r.env).await;
        t += 5000.0;
    }
    assert!(r.env.sent().is_empty());
}

#[tokio::test]
async fn schalter_aus_liest_nichts_kurze_dauer_bei_langsamem_takt() {
    let o = opts();
    let mut r = rig(Fake::modbus(regs(Ok(vec![65535.0, 65535.0]), Ok(vec![0.0]))), None);
    r.cfg["monitoring"] = json!({ "setpointWatchdog": { "enabled": false } });
    r.run(o.hold_ms * 2.0).await;
    assert!(r.env.sent().is_empty() && r.fake.reads().is_empty());
    for (to, want) in [(30.0 * 60_000.0, 1usize), (5.0 * 60_000.0, 0)] {
        let mut r = rig(Fake::modbus(regs(Ok(vec![65535.0, 65535.0]), Ok(vec![0.0]))), None);
        r.cfg["meterPollMs"] = json!(60000);
        r.cfg["monitoring"] = json!({ "setpointWatchdog": { "holdMinutes": 1 } });
        run(&mut r.wd, &mut r.st, &r.cfg, &r.env, 0.0, to, 60_000.0).await;
        assert_eq!(r.env.sent().len(), want);
    }
}

// ── Monotone Uhr (monotone-uhr-setpoint-follow.test.js) ──

const WALL0: f64 = 1_800_000_000_000.0;

async fn poll(wd: &mut SetpointFollowWatchdog, st: &mut J, cfg: &J, env: &Env, wall: f64, mono: f64) {
    st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": wall, "batteryPowerW": wall, "soc": wall });
    tick(wd, st, cfg, TickTime::both(wall, mono), env).await;
}

#[tokio::test]
async fn mono_ruecksprung_mitten_in_der_episode() {
    let o = opts();
    for jump in [-3_600_000.0, 3_600_000.0] {
        let env = Env::default();
        let mut st = base_state();
        let mut wd = SetpointFollowWatchdog::new(None);
        let (mut wall, mut mono) = (WALL0, 50_000.0);
        let mut t = 0.0;
        while t <= o.hold_ms {
            if t == o.hold_ms / 2.0 {
                wall += jump;
            }
            poll(&mut wd, &mut st, &json!({}), &env, wall, mono).await;
            if t < o.hold_ms {
                wall += 5000.0;
                mono += 5000.0;
            }
            t += 5000.0;
        }
        let sent = env.sent();
        assert_eq!(sent.len(), 1, "Sprung {jump}");
        assert!(sent[0]["body"].as_str().expect("b").contains("Seit 10 Minuten"));
        assert_eq!(st["victron"]["setpointFollow"]["sinceMs"], json!(o.hold_ms as i64));
        if jump < 0.0 {
            assert_eq!(st["victron"]["setpointFollow"]["since"], json!(dvhub_watch::feed_in_cap::iso(WALL0)));
        }
    }
}

#[tokio::test]
async fn mono_ruecksprung_stehende_werte_veralten() {
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(None);
    poll(&mut wd, &mut st, &json!({}), &env, WALL0, 50_000.0).await;
    assert_eq!(wd.state().window.len(), 1);
    wd.tick(&mut st, &json!({}), TickTime::both(WALL0 - 3_600_000.0, 50_000.0 + o.max_age_ms + 5000.0), &env);
    assert_eq!(wd.state().window.len(), 1, "kein neuer Punkt aus veralteten Werten");
}

fn cfg_victron_2704() -> J {
    json!({ "manufacturer": "victron", "victron": { "host": "gx" }, "controlWrite": { "maxDischargeW": { "enabled": true, "address": 2704 } } })
}

#[tokio::test]
async fn mono_ruecklesung_takt_nach_ruecksprung_und_sprung_vorwaerts() {
    // Rücksprung: nach 31 s Laufzeit wieder fällig.
    let fake = Fake::modbus(|a| if a == 2720 { Ok(vec![0.0, 5000.0]) } else { Ok(vec![500.0]) });
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(Some(fake.clone() as Arc<dyn CapTransport>));
    let cfg = cfg_victron_2704();
    poll(&mut wd, &mut st, &cfg, &env, WALL0, 50_000.0).await;
    let n1 = fake.reads().len();
    assert!(n1 >= 1);
    poll(&mut wd, &mut st, &cfg, &env, WALL0 - 3_600_000.0, 50_000.0 + CAP_READ_EVERY_MS + 1000.0).await;
    assert!(fake.reads().len() > n1);
    // Sprung vorwärts: keine vorzeitige Rücklesung.
    let fake = Fake::modbus(|a| if a == 2720 { Ok(vec![0.0, 5000.0]) } else { Ok(vec![500.0]) });
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(Some(fake.clone() as Arc<dyn CapTransport>));
    poll(&mut wd, &mut st, &cfg, &env, WALL0, 50_000.0).await;
    let n1 = fake.reads().len();
    poll(&mut wd, &mut st, &cfg, &env, WALL0 + 3_600_000.0, 55_000.0).await;
    assert_eq!(fake.reads().len(), n1);
}

#[tokio::test]
async fn mono_sprung_vorwaerts_neuere_sperre_aus_peak_shaving_geht_vor() {
    let fake = Fake::modbus(|a| if a == 2720 { Ok(vec![65535.0, 65535.0]) } else { Ok(vec![0.0]) });
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(Some(fake as Arc<dyn CapTransport>));
    let cfg = cfg_victron_2704();
    let (mut wall, mut mono) = (WALL0, 50_000.0);
    poll(&mut wd, &mut st, &cfg, &env, wall, mono).await;
    let n = wd.state().window.len();
    wall += 29_000.0;
    mono += 29_000.0;
    st["ctrl"] = json!({ "_peakShaving": { "readback": { "value": 0, "at": wall, "ambiguousZero": false } } });
    wall += 1000.0 + 30_000.0;
    mono += 1000.0;
    poll(&mut wd, &mut st, &cfg, &env, wall, mono).await;
    assert_eq!(wd.state().window.len(), n, "Sperre entschuldigt");
}

#[tokio::test]
async fn erzeuger_marken_zaehlen_nur_im_betrieb() {
    // A24: mit Marken (`$mono`) ist ein Stempel nach einem Rücksprung so alt, wie die monotone Uhr sagt.
    let o = opts();
    let env = Env::default();
    let mut st = base_state();
    let mut wd = SetpointFollowWatchdog::new(None);
    let mono = 1_000_000.0;
    st["victron"]["fieldUpdatedAt"] = json!({ "gridSetpointW": WALL0, "batteryPowerW": WALL0, "soc": WALL0,
        "$mono": { "gridSetpointW": mono - o.max_age_ms - 1.0, "batteryPowerW": mono, "soc": mono } });
    wd.tick(&mut st, &json!({}), TickTime::live(WALL0, mono), &env);
    assert!(wd.state().window.is_empty(), "Sollwert laut Marke veraltet");
    let mut wd = SetpointFollowWatchdog::new(None);
    wd.tick(&mut st, &json!({}), TickTime::both(WALL0, mono), &env);
    assert_eq!(wd.state().window.len(), 1, "ohne Marken Wanduhr: frisch");
}
