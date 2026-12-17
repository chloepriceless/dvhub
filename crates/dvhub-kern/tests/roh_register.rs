//! Roh-Register-Weg am Tor (Node `submitInverter` mit `legacy: {sink: 'inverter', fn, args}` und
//! `admitInverterRun(loop, inHalt)` in `schedule-eval.js` @84694cce): Funktion, Adresse, Wörter und Unit jedes Writes,
//! die Regel der Lauf-Zulassung im Not-Halt, die Adressprüfung wie `assertWireAddress` und MQTT über den Roh-Weg
//! (`fn: 'mqttWrite'`).

mod common;

use common::{Lauf, lauf};
use dvhub_core::{LegacyFn, LegacyWire};
use dvhub_kern::regeltakt::Origin;
use serde_json::{Value, json};

fn wire(func: LegacyFn, address: i64, words: &[u16], unit: Option<u8>) -> LegacyWire {
    LegacyWire { func, address, words: words.to_vec(), unit, target: None }
}

fn take(l: &Lauf) -> Vec<(String, LegacyWire, Option<String>)> {
    l.spur.ops.lock().expect("Sperre").clear();
    l.spur.legacy.lock().expect("Sperre").drain(..).collect()
}

fn cfg() -> Value {
    json!({
        "victron": {"transport": "modbus", "unitId": 100},
        "controlWrite": {
            // Victron-Profil (hersteller/victron.json): int32, FC 16
            "gridSetpointW": {"enabled": true, "fc": 16, "address": 2716, "writeType": "int32", "signed": true, "unitId": 100},
            "maxDischargeW": {"enabled": true, "address": 2704, "unitId": 100},
            "minSocPct": {"enabled": true, "address": 2901, "scale": 0.1, "unitId": 100},
            "chargeCurrentA": {"enabled": true, "address": 2705},
            "wMaxLimPct": {"enabled": true, "address": 40242, "scale": 0.01},
            "wMaxLimEna": {"enabled": true, "address": 40246, "fc": 16}
        },
        "schedule": {"rules": [], "controlKeepaliveMs": 30000},
        "dvControl": {"enabled": true,
            "feedExcessDcPv": {"enabled": true, "address": 2707, "unitId": 100},
            // „nicht einspeisen“ = 1 sperrt
            "dontFeedExcessAcPv": {"enabled": true, "sequence": {
                "1": [{"point": "wMaxLimPct", "value": 0, "saveBefore": true}, {"point": "wMaxLimEna", "value": 1}],
                "0": [{"point": "wMaxLimPct", "restore": true, "restoreDefault": 100}, {"point": "wMaxLimEna", "value": 0}]
            }}}
    })
}

async fn ziel(l: &Lauf, target: &str, value: f64, source: &str) -> Value {
    let mut st = l.kern.st.lock().await;
    l.kern.apply_control_target(&mut st, target, value, source, &Origin::default()).await
}

async fn dv(l: &Lauf, feed_in: bool, reason: &str) {
    let cfg = l.kern.ctx.config.effective();
    let mut st = l.kern.st.lock().await;
    l.kern.apply_dv_victron_control(&mut st, &cfg, feed_in, true, Some(reason)).await;
}

async fn not_halt(l: &Lauf) {
    let mut st = l.kern.st.lock().await;
    st.ctrl["discretionaryWritesPaused"] = json!(true);
    st.ctrl["pausedAt"] = json!(1);
}

#[tokio::test]
async fn sollwerte_mit_funktion_adresse_woertern_und_unit_wie_node() {
    let l = lauf("roh-ziel", cfg()).await;
    // int32 → zwei Wörter, FC 16 (Node `mbWriteMultiple`, values)
    let r = ziel(&l, "gridSetpointW", -500.0, "api_manual_write").await;
    assert_eq!(r["ok"], true, "{r}");
    // ein Wort ohne fc → FC 6 (Node `mbWriteSingle`, value = words[0]); Skala 0.1
    assert_eq!(ziel(&l, "minSocPct", 20.0, "api_manual_write").await["ok"], true);
    // ohne unitId im Punkt: keine Unit im Aufruf (Node `unitId: conf.unitId` = undefined)
    assert_eq!(ziel(&l, "chargeCurrentA", 25.0, "api_manual_write").await["ok"], true);
    assert_eq!(
        take(&l),
        vec![
            ("gridSetpointW".into(), wire(LegacyFn::WriteRegisters, 2716, &[0xffff, 0xfe0c], Some(100)), None),
            ("minSocPct".into(), wire(LegacyFn::WriteSingle, 2901, &[200], Some(100)), None),
            ("chargeCurrentA".into(), wire(LegacyFn::WriteSingle, 2705, &[25], None), None),
        ]
    );
}

#[tokio::test]
async fn dv_flagge_direkt_und_als_sequenz_wie_node() {
    let l = lauf("roh-dv", cfg()).await;
    l.leser.set(40242, &[8000]);
    dv(&l, false, "dv_forced_off").await;
    // Direktregister: der Wert selbst als ein Wort (Node `value: val`); Sequenz: gesichert, dann 0 % und Ena 1 (FC 16)
    assert_eq!(
        take(&l),
        vec![
            ("feedExcessDcPv".into(), wire(LegacyFn::WriteSingle, 2707, &[0], Some(100)), None),
            ("wMaxLimPct".into(), wire(LegacyFn::WriteSingle, 40242, &[0], None), None),
            ("wMaxLimEna".into(), wire(LegacyFn::WriteRegisters, 40246, &[1], None), None),
        ]
    );
    // Freigabe: die gesicherten Wörter zurück
    dv(&l, true, "dv_release").await;
    assert_eq!(
        take(&l),
        vec![
            ("feedExcessDcPv".into(), wire(LegacyFn::WriteSingle, 2707, &[1], Some(100)), None),
            ("wMaxLimPct".into(), wire(LegacyFn::WriteSingle, 40242, &[8000], None), None),
            ("wMaxLimEna".into(), wire(LegacyFn::WriteRegisters, 40246, &[0], None), None),
        ]
    );
}

#[tokio::test]
async fn lauf_zulassung_im_not_halt_traegt_die_regel_des_pfads() {
    let l = lauf("roh-halt", cfg()).await;
    l.leser.set(40242, &[8000]);
    dv(&l, false, "dv_forced_off").await;
    take(&l);
    not_halt(&l).await;
    // Die eine Freigabe der eigenen Sperre: Regel `emergency_stop_release` (Node `admitInverterRun('eval', reason)`)
    dv(&l, true, "emergency_stop_release").await;
    let r = take(&l);
    assert!(!r.is_empty());
    assert!(r.iter().all(|(.., h)| h.as_deref() == Some("emergency_stop_release")), "{r:?}");
    // Feste Grenze über den Begrenzer: Regel `feed_in_limit_arbiter`, auch außerhalb des Not-Halts
    let mut c = cfg();
    c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706, "scale": 100});
    let l = lauf("roh-grenze", c).await;
    l.leser.set(2706, &[46]);
    l.kern.apply_dv_feed_in_limit(Some(3000.0)).await.expect("Grenze");
    assert_eq!(
        take(&l),
        vec![("dvFeedInLimitW".into(), wire(LegacyFn::WriteSingle, 2706, &[30], None), Some("feed_in_limit_arbiter".into()))]
    );
    // Sollwert im Not-Halt nach der Regel der Quelle (Node `admitInverterRun('eval', source)`); außerhalb keine Regel
    let l = lauf("roh-ziel-halt", cfg()).await;
    not_halt(&l).await;
    let res = ziel(&l, "maxDischargeW", 2000.0, "peak_shaving_restore").await;
    let r = take(&l);
    assert!(r.iter().all(|(.., h)| h.as_deref() == Some("peak_shaving_restore")), "{res} {r:?}");
}

#[tokio::test]
async fn adresse_wie_assert_wire_address() {
    // Fehlende/ungültige Adresse fängt der Pfad schon selbst ab (`no valid register address …`); hier: Text mit ganzer
    // Zahl gilt (Node `/^-?\d+$/` nach trim); außerhalb 16 Bit kommt die Absicht wie Node am Tor an (der Transport
    // scheitert dort, siehe `replay_dv::echtes_tor_nimmt_jede_absicht_an`).
    let mut c = cfg();
    c["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": "2704 "});
    c["controlWrite"]["minSocPct"] = json!({"enabled": true, "address": 70000});
    let l = lauf("roh-adresse", c).await;
    let r = ziel(&l, "maxDischargeW", 2000.0, "api_manual_write").await;
    assert_eq!(r["ok"], true, "{r}");
    let r = ziel(&l, "minSocPct", 20.0, "api_manual_write").await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(
        take(&l),
        vec![
            ("maxDischargeW".into(), wire(LegacyFn::WriteSingle, 2704, &[2000], None), None),
            ("minSocPct".into(), wire(LegacyFn::WriteSingle, 70000, &[20], None), None),
        ]
    );
}

/// Fehlertext mit der Adresse wie Node `JSON.stringify(conf.address)` (`-5`, nicht `-5.0`).
#[tokio::test]
async fn adresse_im_fehlertext_wie_json_stringify() {
    let mut c = cfg();
    c["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": -5.0});
    let l = lauf("roh-adresse-text", c).await;
    let r = ziel(&l, "maxDischargeW", 2000.0, "api_manual_write").await;
    assert_eq!(r["error"], "no valid register address for maxDischargeW (address=-5), write blocked", "{r}");
    assert!(take(&l).is_empty());
}

#[tokio::test]
async fn mqtt_ueber_den_roh_weg() {
    let mut c = cfg();
    c["victron"]["transport"] = json!("mqtt");
    let l = lauf("roh-mqtt", c).await;
    assert_eq!(ziel(&l, "gridSetpointW", -500.0, "api_manual_write").await["ok"], true);
    dv(&l, false, "dv_forced_off").await;
    // Node `legacy = { sink, fn: 'mqttWrite', args: [op.point, op.value] }`: jeder MQTT-Write mit Lauf-Zulassung.
    let r = take(&l);
    let punkte: Vec<&str> = r.iter().map(|(p, ..)| p.as_str()).collect();
    assert!(punkte.contains(&"gridSetpointW") && punkte.contains(&"feedExcessDcPv"), "{r:?}");
    assert!(r.iter().all(|(_, w, _)| *w == LegacyWire::mqtt()), "{r:?}");
}

/// 02 P0: wechselt die MQTT-Verbindung während eines Laufs, geht dessen Rest nicht an das neue Gerät; der nächste Lauf schreibt.
#[tokio::test]
async fn mqtt_verbindungswechsel_im_lauf_sendet_nichts() {
    let mut c = cfg();
    c["victron"]["transport"] = json!("mqtt");
    c["victron"]["mqtt"] = json!({"broker": "mqtt://127.0.0.1:1"});
    let l = lauf("roh-mqtt-wechsel", c).await;
    let alt = l.kern.ctx.config.effective();
    let mut neu = (*l.kern.ctx.config.current()).clone();
    neu.effective_config["victron"]["mqtt"]["broker"] = json!("mqtt://127.0.0.1:2");
    l.kern.ctx.config.publish(neu);
    {
        let mut st = l.kern.st.lock().await;
        l.kern.apply_dv_victron_control(&mut st, &alt, false, true, Some("dv_forced_off")).await;
    }
    assert_eq!(take(&l), vec![]);
    dv(&l, false, "dv_forced_off").await;
    assert!(take(&l).iter().any(|(p, ..)| p == "feedExcessDcPv"), "nächster Lauf schreibt");
}

/// Nulleinspeise-Deckel (Node `zfiWriteRaw`): genau ein Rohwort, FC 16 nur, wenn der Punkt ihn verlangt; die eine
/// Rücknahme im Not-Halt mit der Regel `emergency_stop_release` (Node `admitInverterRun('zfi', 'emergency_stop_release')`).
#[tokio::test]
async fn deckel_mit_einem_rohwort_und_ruecknahme_im_not_halt() {
    let l = lauf(
        "roh-zfi",
        json!({
            "victron": {"transport": "modbus"},
            "controlWrite": {
                "wMaxLimPct": {"enabled": true, "address": 40242, "scale": 0.01},
                "wMaxLimPctRvrtTms": {"enabled": true, "address": 40244},
                "wMaxLimEna": {"enabled": true, "address": 40246, "fc": 16}
            },
            "schedule": {"rules": []},
            "dvControl": {"enabled": true, "zeroFeedIn": {"enabled": true}}
        }),
    )
    .await;
    let live = |l: &Lauf| {
        use dvhub_types::Clock;
        let now = l.clock.now_ms();
        l.victron.set(json!({"soc": 97, "gridImportW": 0, "gridExportW": 0, "selfConsumptionW": 2050,
            "fieldUpdatedAt": {"soc": now, "selfConsumptionW": now}}));
        l.meter.set(json!({"ok": true, "updatedAt": now}));
    };
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_lastDvFeedIn"] = json!(false);
        st.ctrl["_dvBlockReason"] = json!("negative_price_protection");
    }
    live(&l);
    l.kern.zero_feed_in_tick().await;
    l.clock.advance(5_000);
    live(&l);
    l.kern.zero_feed_in_tick().await;
    assert_eq!(
        take(&l),
        vec![
            ("wMaxLimPctRvrtTms".into(), wire(LegacyFn::WriteSingle, 40244, &[300], None), None),
            ("wMaxLimPct".into(), wire(LegacyFn::WriteSingle, 40242, &[2000], None), None),
            ("wMaxLimEna".into(), wire(LegacyFn::WriteRegisters, 40246, &[1], None), None),
        ]
    );
    not_halt(&l).await;
    l.clock.advance(5_000);
    live(&l);
    l.kern.zero_feed_in_tick().await;
    assert_eq!(
        take(&l),
        vec![("wMaxLimEna".into(), wire(LegacyFn::WriteRegisters, 40246, &[0], None), Some("emergency_stop_release".into()))]
    );
}
