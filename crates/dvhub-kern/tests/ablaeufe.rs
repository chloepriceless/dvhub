//! Eigene Ablauftests: DC-Export-Modus („100 % Einspeisung“), EOS „Akku halten“ (`closedLoopHold`) und
//! Verkaufs-Preisboden (`optimizer.minSellPriceCtKwh`).
//!
//! Fälle nach den Node-Tests @84694cce (`dc-export-mode*.test.js`, `eos-grid-hold*.test.js`,
//! `sell-price-floor.test.js`).

mod common;

use common::{Lauf, NOON, events, lauf};
use dvhub_core::Slice;
use dvhub_core::ports::{PriceSlot, PriceSource, UserPrice};
use dvhub_types::Clock;
use serde_json::{Value, json};
use std::sync::Arc;

struct Preis(f64);
impl PriceSource for Preis {
    fn slots(&self, f: i64, _t: i64) -> Vec<PriceSlot> {
        vec![PriceSlot { ts_ms: f - 1, end_ts_ms: f + 900_000, ct_kwh: self.0, source: "test".into(), estimated: false }]
    }
    fn slot_price(&self, _ts: i64) -> Option<UserPrice> {
        None
    }
}

fn cfg() -> Value {
    json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {"gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000}},
        "schedule": {"rules": [], "defaultGridSetpointW": -50},
        "dvControl": {"enabled": false}
    })
}

fn live(l: &Lauf, v: Value) {
    let now = l.clock.now_ms();
    let mut v = v;
    let keys: Vec<String> = v.as_object().expect("Objekt").keys().cloned().collect();
    v["fieldUpdatedAt"] = Value::Object(keys.into_iter().map(|k| (k, json!(now))).collect());
    l.victron.set(v);
}

fn sources(l: &Lauf) -> Vec<(f64, String)> {
    l.spur
        .ops
        .lock()
        .expect("Sperre")
        .drain(..)
        .filter(|o| o.point == "gridSetpointW")
        .map(|o| {
            let v = match o.value {
                dvhub_record::write::EngValue::Number(x) => x,
                _ => f64::NAN,
            };
            (v, o.source)
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------------------------
// DC-Export
// ------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn dc_export_speist_pv_ueberschuss_ein() {
    let mut c = cfg();
    c["dcExportMode"] = json!({"enabled": true, "bufferW": 100});
    c["schedule"]["rules"] = json!([{"id": "dc", "target": "dcExportMode", "value": 1, "start": "00:00", "end": "23:59"}]);
    let l = lauf("dc", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 95, "pvTotalW": 6000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    // Reserve = Last 1000 + Puffer 100 + Akku-Verlust round(1000 · 8 %) = 1180 → −4820
    assert_eq!(sources(&l), vec![(-4820.0, "dc_export_mode".into())]);
    let a = events(&l.kern, "dc_export_mode_active");
    assert_eq!(a.len(), 1);
    assert_eq!((a[0]["exportW"].clone(), a[0]["battEffSurchargeW"].clone()), (json!(-4820), json!(80)));
    // kleine Änderung (< 50 W) innerhalb 60 s: kein neuer Write
    l.clock.advance(15_000);
    live(&l, json!({"soc": 95, "pvTotalW": 6020, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert!(sources(&l).is_empty());
    // große Änderung: neu
    l.clock.advance(15_000);
    live(&l, json!({"soc": 95, "pvTotalW": 8000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-6820.0, "dc_export_mode".into())]);
    // negativer Preis: keine DC-Einspeisung
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-0.5)));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())], "der Netz-Standard löst den letzten Export ab");
    assert_eq!(events(&l.kern, "pv_export_price_blocked"), vec![json!({"currentPrice": -0.5})]);
    // Regel aus → Meldung „aus“; der Standardwert steht schon am Gerät
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    {
        let mut st = l.kern.st.lock().await;
        st.set_rules(vec![]);
    }
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert!(sources(&l).is_empty());
    assert_eq!(events(&l.kern, "dc_export_mode_off").len(), 1);
}

#[tokio::test]
async fn dc_export_soc_waechter_vor_der_ladefrist() {
    let mut c = cfg();
    c["dcExportMode"] = json!({"enabled": true, "targetSocPct": 90, "chargeDeadlineHour": 13, "chargeGuardHours": 2});
    c["schedule"]["rules"] = json!([{"id": "dc", "target": "dcExportMode", "value": 1, "start": "00:00", "end": "23:59"}]);
    let l = lauf("dc-guard", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 50, "pvTotalW": 6000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())], "Akku zuerst laden");
    assert_eq!(
        events(&l.kern, "dc_export_soc_guard"),
        vec![json!({"currentSoc": 50, "dcTargetSoc": 90, "dcDeadlineHour": 13, "currentHour": 12})]
    );
}

// ------------------------------------------------------------------------------------------------------------------
// Gestrecktes PV-Laden unter der Einspeisegrenze (A-P09-39)
// ------------------------------------------------------------------------------------------------------------------

fn stretch_cfg(default: Value) -> Value {
    let mut c = cfg();
    c["schedule"]["defaultGridSetpointW"] = default;
    c["optimizer"] = json!({"enabled": true});
    c["feedInCap"] = json!({"mode": "watts", "watts": 6000});
    c["schedule"]["rules"] = json!([{
        "id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "dcExportMode", "value": 1,
        "autoManaged": true, "start": "00:00", "end": "23:59", "planAt": NOON,
        "pvStretch": {"minChargeW": 0, "minSocPct": 40, "minPvW": 3000},
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 600_000
    }]);
    c
}

#[tokio::test]
async fn gestrecktes_laden_speist_den_ueberschuss_bis_zur_grenze_ein() {
    let l = lauf("stretch", stretch_cfg(json!(-50))).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 50, "pvAcW": 5000, "pvTotalW": 5000, "selfConsumptionW": 500, "batteryPowerW": 0}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-4400.0, "dc_export_mode".into())]);
    // Mittagsspitze: genau die Grenze, der Rest lädt den Akku.
    l.clock.advance(5_000);
    live(&l, json!({"soc": 50, "pvAcW": 9000, "pvTotalW": 9000, "selfConsumptionW": 500, "batteryPowerW": 0}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-6000.0, "dc_export_mode".into())]);
    // Wolke: sofort normal laden, und erst nach einer Minute zurück.
    l.clock.advance(5_000);
    live(&l, json!({"soc": 50, "pvAcW": 2000, "pvTotalW": 2000, "selfConsumptionW": 500, "batteryPowerW": -4000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
    assert_eq!(events(&l.kern, "pv_stretch_normal"), vec![json!({"reason": "pv_below_cautious"})]);
    for (wait, want) in [(30_000, vec![]), (30_000, vec![(-6000.0, "dc_export_mode".to_string())])] {
        l.clock.advance(wait);
        live(&l, json!({"soc": 50, "pvAcW": 9000, "pvTotalW": 9000, "selfConsumptionW": 500, "batteryPowerW": 0}));
        l.kern.evaluate_schedule().await;
        let got: Vec<_> = sources(&l).into_iter().filter(|s| s.1 != "default").collect();
        assert_eq!(got, want);
    }
    // Alte Messwerte: normal laden.
    l.clock.advance(31_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
}

#[tokio::test]
async fn gestrecktes_laden_laesst_ohne_standardwert_keine_einspeisung_stehen() {
    let l = lauf("stretch-null", stretch_cfg(Value::Null)).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 50, "pvAcW": 5000, "pvTotalW": 5000, "selfConsumptionW": 500, "batteryPowerW": 0}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-4400.0, "dc_export_mode".into())]);
    // Plan weg: genau einmal zurück auf 0 W.
    l.kern.st.lock().await.set_rules(vec![]);
    for want in [vec![(0.0, "pv_stretch_release".to_string())], vec![]] {
        l.clock.advance(5_000);
        l.kern.evaluate_schedule().await;
        assert_eq!(sources(&l), want);
    }
}

/// Not-Halt mitten in der Einspeisung: DVhub schreibt den Netz-Sollwert nicht mehr, auch keine Rücknahme (Entscheidung
/// Christin 10.11.2026: „das was in Victron drinsteht – nichts ändern“).
#[tokio::test]
async fn gestrecktes_laden_endet_mit_dem_not_halt() {
    let l = lauf("stretch-halt", stretch_cfg(json!(-50))).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    let sonne = json!({"soc": 50, "pvAcW": 5000, "pvTotalW": 5000, "selfConsumptionW": 500, "batteryPowerW": 0});
    live(&l, sonne.clone());
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-4400.0, "dc_export_mode".into())]);
    l.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    assert!(sources(&l).is_empty());
    for _ in 0..4 {
        l.clock.advance(61_000);
        live(&l, sonne.clone());
        l.kern.evaluate_schedule().await;
        assert!(sources(&l).is_empty());
    }
}

#[tokio::test]
async fn gestrecktes_laden_weicht_hand_14a_und_negativem_preis() {
    let sonne = json!({"soc": 50, "pvAcW": 5000, "pvTotalW": 5000, "selfConsumptionW": 500, "batteryPowerW": 0});
    let l = lauf("stretch-neg", stretch_cfg(json!(-50))).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-0.5)));
    live(&l, sonne.clone());
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);

    let l = lauf("stretch-14a", stretch_cfg(json!(-50))).await;
    let p14a = l.kern.ctx.state.writer(Slice::P14a).expect("§14a-Schreiber");
    p14a.update(|v| *v = json!({"active": true, "limitW": 4200}));
    live(&l, sonne.clone());
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);

    let mut c = stretch_cfg(json!(-50));
    let hand = json!({"id": "hand", "target": "gridSetpointW", "value": 0, "start": "00:00", "end": "23:59"});
    c["schedule"]["rules"].as_array_mut().expect("Liste").push(hand);
    let l = lauf("stretch-hand", c).await;
    live(&l, sonne);
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(0.0, "rule:hand".into())]);
}

#[tokio::test]
async fn platz_schaffen_bleibt_unter_der_grenze_und_ueber_dem_plan() {
    let mut c = stretch_cfg(json!(-50));
    c["optimizer"]["allowGridDischarge"] = json!(true);
    c["schedule"]["rules"] = json!([{
        "id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": -5000,
        "closedLoopExport": true, "batteryShareW": 5000, "minSocPct": 40,
        "autoManaged": true, "start": "00:00", "end": "23:59", "planAt": NOON,
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 600_000
    }]);
    let l = lauf("platz", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    let tick = |soc: i64, pv: i64| json!({"soc": soc, "pvAcW": pv, "pvTotalW": pv, "selfConsumptionW": 500, "batteryPowerW": 0});
    for (soc, pv, want) in [(50, 0, -5000.0), (50, 3500, -6000.0), (39, 3500, -3000.0)] {
        live(&l, tick(soc, pv));
        l.kern.evaluate_schedule().await;
        assert_eq!(sources(&l).first().map(|s| s.0), Some(want), "SoC {soc} PV {pv}");
        l.clock.advance(5_000);
    }
}

// ------------------------------------------------------------------------------------------------------------------
// EOS „Akku halten“
// ------------------------------------------------------------------------------------------------------------------

fn eos_hold_cfg() -> Value {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true});
    c["schedule"]["rules"] = json!([{
        "id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": 0,
        "closedLoopHold": true, "start": "00:00", "end": "23:59",
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 600_000
    }]);
    c
}

#[tokio::test]
async fn eos_akku_halten_netz_deckt_die_last() {
    let l = lauf("eos-hold", eos_hold_cfg()).await;
    live(&l, json!({"soc": 60, "pvTotalW": 1000, "selfConsumptionW": 3000}));
    l.kern.evaluate_schedule().await;
    // Netto-Last 2000 − Abstand 50 → 1950 W Bezug, Akku ≈ 0
    assert_eq!(sources(&l), vec![(1950.0, "eos_grid_hold".into())]);
    assert_eq!(
        events(&l.kern, "eos_grid_hold"),
        vec![json!({"known": true, "loadW": 3000, "pvW": 1000, "marginW": 50, "gridSetpointW": 1950, "evPlanned": false})]
    );
    let c = l.kern.ctx.state.get(Slice::Ctrl);
    assert_eq!(c["eosGridHold"]["valueW"], 1950);
    assert_eq!(c["eosGridHold"]["ruleId"], "eos-1");
    // Last unbekannt → 0 W (kein Netzladen auf Verdacht)
    l.clock.advance(15_000);
    live(&l, json!({"soc": 60, "pvTotalW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(0.0, "eos_grid_hold".into())]);
    assert_eq!(events(&l.kern, "eos_grid_hold")[1]["known"], false);
}

/// An der Reserve (A-P09-43): höchstens der geplante Bezug (800 W), nie mehr als die gemessene Last, sonst 0 W.
#[tokio::test]
async fn eos_reserve_haelt_den_geplanten_bezug() {
    let mut c = eos_hold_cfg();
    c["schedule"]["rules"][0]["reserveHold"] = json!(true);
    c["schedule"]["rules"][0]["value"] = json!(800);
    let l = lauf("eos-reserve", c).await;
    for (load, want) in [(json!(850), 800.0), (json!(3000), 800.0), (json!(400), 350.0), (json!(null), 0.0)] {
        live(&l, json!({"soc": 20, "pvTotalW": 0, "selfConsumptionW": load}));
        l.kern.evaluate_schedule().await;
        assert_eq!(l.kern.ctx.state.get(Slice::Ctrl)["eosGridHold"]["valueW"].as_f64(), Some(want), "Last {load}");
        l.clock.advance(15_000);
    }
}

#[tokio::test]
async fn eos_akku_halten_mit_auto_groesserer_abstand() {
    let mut c = eos_hold_cfg();
    c["schedule"]["rules"][0]["evPlanned"] = json!(true);
    let l = lauf("eos-hold-ev", c).await;
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 3000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(2000.0, "eos_grid_hold".into())]);
}

/// Voller Akku und gesperrte Einspeisung: Die Solarregler liefern nur, was abgenommen wird. Ohne Abstand nähme das Netz die
/// ganze Last, und die PV bliebe gedrosselt. Deshalb mindestens 100 W, auch wenn kleiner eingestellt.
#[tokio::test]
async fn eos_akku_halten_voll_ohne_einspeisung_laesst_der_pv_platz() {
    for (name, eigen, auto, einspeisung, soc, alt, abstand) in [
        ("voll-zu", None, false, json!(false), json!(99), false, 100.0),
        ("voll-offen", None, false, json!(true), json!(99), false, 50.0),
        ("nicht-voll", None, false, json!(false), json!(94), false, 50.0),
        ("ab-95", None, false, json!(false), json!(95), false, 100.0),
        ("eingestellt-0", Some(0), false, json!(false), json!(99), false, 100.0),
        ("eingestellt-0-offen", Some(0), false, json!(true), json!(99), false, 0.0),
        ("eingestellt-400", Some(400), false, json!(false), json!(99), false, 400.0),
        ("auto", None, true, json!(false), json!(99), false, 1000.0),
        // Ladestand oder Einspeisung unbekannt: lieber Platz lassen
        ("soc-fehlt", None, false, json!(false), json!(null), false, 100.0),
        ("soc-alt", None, false, json!(false), json!(60), true, 100.0),
        ("einspeisung-unbekannt", None, false, json!(null), json!(99), false, 100.0),
    ] {
        let mut c = eos_hold_cfg();
        if let Some(w) = eigen {
            c["optimizer"]["eosGridHoldMarginW"] = json!(w);
        }
        c["schedule"]["rules"][0]["evPlanned"] = json!(auto);
        let l = lauf(&format!("eos-hold-{name}"), c).await;
        l.kern.st.lock().await.ctrl["_lastDvFeedIn"] = einspeisung;
        let werte = json!({"soc": soc, "pvTotalW": 1000, "selfConsumptionW": 3000});
        live(&l, werte.clone());
        if alt {
            let mut v = werte;
            v["fieldUpdatedAt"] = json!({"soc": NOON - 600_000, "selfConsumptionW": NOON, "pvTotalW": NOON});
            l.victron.set(v);
        }
        l.kern.evaluate_schedule().await;
        assert_eq!(sources(&l), vec![(2000.0 - abstand, "eos_grid_hold".into())], "{name}");
    }
}

/// Im Betrieb stehen die Vorgaben schon in der Konfiguration; sie müssen zu denen des Kerns passen.
#[tokio::test]
async fn eos_akku_halten_mit_den_ausgelieferten_vorgaben() {
    let mut c = eos_hold_cfg();
    c["optimizer"]["eosGridHoldMarginW"] = dvhub_config::data::defaults()["optimizer"]["eosGridHoldMarginW"].clone();
    let l = lauf("eos-hold-vorgabe", c).await;
    live(&l, json!({"soc": 60, "pvTotalW": 1000, "selfConsumptionW": 3000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(1950.0, "eos_grid_hold".into())]);
    let liste: serde_json::Value = serde_json::from_str(include_str!("../../dvhub-api/data/config-definition.json")).expect("Liste");
    let text = liste.to_string();
    assert!(
        text.contains("\"eosGridHoldMarginW\":50") && !text.contains("\"eosGridHoldMarginW\":300"),
        "Oberfläche zeigt eine andere Vorgabe"
    );
}

/// Derselbe Fall als Regelkreis: Aus der Drosselung (0 W) arbeitet sich die PV wieder hoch, bis sie die Last trägt.
#[tokio::test]
async fn eos_akku_halten_gedrosselte_pv_kommt_zurueck() {
    for eigen in [None, Some(0)] {
        let mut c = eos_hold_cfg();
        if let Some(w) = eigen {
            c["optimizer"]["eosGridHoldMarginW"] = json!(w);
        }
        // Die Sperre kommt hier auf dem echten Weg: negativer Börsenpreis.
        c["dvControl"] = json!({"enabled": true, "negativePriceProtection": {"enabled": true}});
        let l = lauf(&format!("eos-hold-hoch-{}", eigen.is_some()), c).await;
        l.kern.ctx.ports.prices.install(Arc::new(Preis(-0.5)));
        let (last, sonne) = (1500.0_f64, 5000.0_f64);
        let mut pv = 0.0_f64;
        for _ in 0..30 {
            live(&l, json!({"soc": 100, "pvTotalW": pv, "selfConsumptionW": last}));
            l.kern.evaluate_schedule().await;
            let netz = l.kern.ctx.state.get(Slice::Ctrl)["eosGridHold"]["valueW"].as_f64().expect("Halten");
            // Voller Akku nimmt nichts: Die PV liefert genau den Rest der Last.
            pv = (last - netz).clamp(0.0, sonne);
            l.clock.advance(15_000);
        }
        assert!(pv >= 1400.0, "PV bleibt bei {pv} W hängen (eingestellt: {eigen:?})");
    }
}

#[tokio::test]
async fn eos_akku_halten_endet_mit_dem_slot() {
    let l = lauf("eos-hold-end", eos_hold_cfg()).await;
    live(&l, json!({"soc": 60, "pvTotalW": 1000, "selfConsumptionW": 3000}));
    l.kern.evaluate_schedule().await;
    sources(&l);
    l.clock.advance(600_000);
    live(&l, json!({"soc": 60, "pvTotalW": 1000, "selfConsumptionW": 3000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
    assert!(l.kern.ctx.state.get(Slice::Ctrl)["eosGridHold"].is_null());
}

// ------------------------------------------------------------------------------------------------------------------
// Verkaufs-Preisboden
// ------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn verkaufs_preisboden_haelt_zwangseinspeisung_zurueck() {
    let mut c = cfg();
    c["optimizer"] = json!({"minSellPriceCtKwh": 6, "allowGridDischarge": true});
    c["schedule"]["rules"] = json!([{"id": "verkauf", "target": "gridSetpointW", "value": -3000, "start": "00:00", "end": "23:59"}]);
    let l = lauf("sell-floor", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(4.0)));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "sell_price_floor".into())]);
    assert_eq!(
        events(&l.kern, "sell_price_floor_hold"),
        vec![json!({"price": 4, "floor": 6, "suppressed": -3000, "held": -50, "source": "rule:verkauf"})]
    );
    // gleicher Fall: nicht erneut melden
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(events(&l.kern, "sell_price_floor_hold").len(), 1);
    // Preis über dem Boden → verkaufen
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-3000.0, "rule:verkauf".into())]);
}

#[tokio::test]
async fn verkaufs_preisboden_nur_fuer_zwangseinspeisung() {
    let mut c = cfg();
    c["optimizer"] = json!({"minSellPriceCtKwh": 6, "allowGridDischarge": true});
    c["schedule"]["rules"] = json!([{"id": "klein", "target": "gridSetpointW", "value": -500, "start": "00:00", "end": "23:59"}]);
    let l = lauf("sell-floor-small", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(4.0)));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-500.0, "rule:klein".into())], "über −1000 W kein Boden");
}

// ------------------------------------------------------------------------------------------------------------------
// Regeln von Hand
// ------------------------------------------------------------------------------------------------------------------

fn hand(value: i64) -> Value {
    json!({"id": "hand", "target": "gridSetpointW", "value": value, "start": "00:00", "end": "23:59"})
}

#[tokio::test]
async fn handregel_geht_vor_plan_pv_einspeisen() {
    let mut c = cfg();
    c["dcExportMode"] = json!({"enabled": true, "bufferW": 100});
    c["schedule"]["rules"] = json!([
        {"id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "dcExportMode", "value": 1,
         "autoManaged": true, "start": "00:00", "end": "23:59", "planAt": NOON, "slotTs": NOON - 300_000, "slotEndTs": NOON + 600_000},
        hand(0)
    ]);
    let l = lauf("hand-vor-plan", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 95, "pvTotalW": 6000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    // 0 W der Regel; darunter liegt nur der Einspeise-Puffer (hier 50 W).
    assert_eq!(sources(&l), vec![(-50.0, "rule:hand".into())]);
}

#[tokio::test]
async fn pv_einspeisen_bei_negativem_preis_gibt_den_letzten_export_ab() {
    let mut c = cfg();
    c["dcExportMode"] = json!({"enabled": true, "bufferW": 100});
    c["schedule"]["rules"] = json!([{"id": "dc", "target": "dcExportMode", "value": 1, "start": "00:00", "end": "23:59"}]);
    let l = lauf("dc-negativ", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
    live(&l, json!({"soc": 95, "pvTotalW": 6000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-4820.0, "dc_export_mode".into())]);
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-0.5)));
    l.clock.advance(15_000);
    live(&l, json!({"soc": 95, "pvTotalW": 6000, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
}

/// Netzladen ist ab Werk verboten: Die Regel wird abgelehnt, der vorige Sollwert darf nicht stehen bleiben.
#[tokio::test]
async fn abgelehnter_regelwert_wird_durch_den_netz_standard_ersetzt() {
    let mut c = cfg();
    c["schedule"]["rules"] = json!([hand(4000)]);
    let l = lauf("regel-abgelehnt", c).await;
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
}

#[tokio::test]
async fn einmal_regel_laeuft_nach_neustart_nicht_noch_einmal() {
    let l = lauf("regel-neustart", cfg()).await;
    let regel = json!({"id": "abend", "target": "gridSetpointW", "value": -100, "start": "00:00", "end": "23:59"});
    let (status, body) = l.kern.set_schedule_rules(&json!({"rules": [regel]})).await;
    assert_eq!(status, 200, "{body}");
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    let datei = l.kern.ctx.paths.state_file("schedule-rules.json");
    dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(60)).expect("gespeichert");
    let text = std::fs::read_to_string(&datei).expect("Datei");
    assert!(text.contains(&format!(r#""_wasActive":{NOON}"#)), "Merker „lief schon“ mit Zeitpunkt: {text}");
}

/// Regel 11:00–13:00 läuft um 12 Uhr an; `start_ms` ist die Uhr beim Neustart. Liefert den neuen Lauf und seine Writes.
async fn nach_neustart(name: &str, start_ms: i64) -> (common::Lauf, Vec<(f64, String)>) {
    let l = lauf(name, cfg()).await;
    let regel = json!({"id": "mittag", "target": "gridSetpointW", "value": -100, "start": "11:00", "end": "13:00"});
    assert_eq!(l.kern.set_schedule_rules(&json!({"rules": [regel]})).await.0, 200);
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-100.0, "rule:mittag".into())]);
    let datei = l.kern.ctx.paths.state_file("schedule-rules.json");
    dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(60)).expect("gespeichert");
    let neu = common::lauf_in(l.dir.clone(), cfg(), start_ms).await;
    live(&neu, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    neu.kern.evaluate_schedule().await;
    let got = sources(&neu);
    (neu, got)
}

async fn an(l: &common::Lauf) -> bool {
    l.kern.st.lock().await.rules()[0]["enabled"] != json!(false)
}

#[tokio::test]
async fn einmal_regel_nach_neustart_am_selben_tag_am_naechsten_und_mit_falscher_uhr() {
    const TAG: i64 = 86_400_000;
    let regel = vec![(-100.0, "rule:mittag".to_string())];
    let std = vec![(-50.0, "default".to_string())];
    let (l, got) = nach_neustart("neustart-gleich", NOON + 600_000).await;
    assert_eq!(got, regel, "selbes Fenster: läuft weiter");
    assert!(an(&l).await);
    let (l, got) = nach_neustart("neustart-morgen", NOON + TAG).await;
    assert_eq!(got, std, "nächster Tag, im Fenster: nicht noch einmal");
    assert!(!an(&l).await);
    // Uhr beim Start zurück (ohne Echtzeituhr): nichts abschalten; nach dem Stellen läuft die Regel weiter.
    for (name, falsch) in [("neustart-1970", 1_000_000), ("neustart-gestern", NOON - TAG - 4 * 3_600_000)] {
        let (l, _) = nach_neustart(name, falsch).await;
        assert!(an(&l).await, "{name}");
        l.clock.advance(NOON + 900_000 - falsch);
        live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
        l.kern.evaluate_schedule().await;
        assert_eq!(sources(&l).last().map(|x| x.0), Some(-100.0), "{name}");
        assert!(an(&l).await, "{name}");
    }
}

#[tokio::test]
async fn wirkungslose_handregeln_werden_mit_grund_abgelehnt() {
    let l = lauf("regel-pruefung", cfg()).await;
    let regel = |k: &str, v: Value| {
        let mut r = hand(-100);
        r[k] = v;
        r
    };
    for (r, code) in [
        (regel("end", json!("00:00")), "rule_window_empty"),
        (regel("start", json!("24:00")), "rule_time_invalid"),
        (regel("target", json!("gibtEsNicht")), "rule_target_unknown"),
        (regel("value", json!("")), "rule_value_missing"),
        (regel("value", json!(100_000_000)), "rule_value_out_of_range"),
    ] {
        let (status, body) = l.kern.set_schedule_rules(&json!({"rules": [r]})).await;
        assert_eq!((status, body["error"].as_str()), (400, Some(code)), "{body}");
    }
    let (status, body) = l.kern.set_schedule_rules(&json!({"rules": [hand(-100)]})).await;
    assert_eq!(status, 200, "{body}");
}

/// Ein Slot von einer Stunde über das Ende der Sommerzeit beginnt und endet zur gleichen Uhrzeit (02:00 bis 02:00).
#[tokio::test]
async fn plan_slot_mit_gleicher_uhrzeit_gilt_nach_zeitstempel() {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true});
    c["schedule"]["rules"] = json!([{"id": "opt-2", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW",
        "value": -900, "autoManaged": true, "start": "02:00", "end": "02:00", "planAt": NOON,
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 3_300_000}]);
    c["optimizer"]["allowGridDischarge"] = json!(true);
    let l = lauf("sommerzeit", c).await;
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l).first().map(|x| x.0), Some(-900.0));
    // Auch im nächsten Takt: Das Aufräumen am Taktende schaltet den laufenden Slot nicht ab.
    for _ in 0..3 {
        l.clock.advance(31_000);
        live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
        l.kern.evaluate_schedule().await;
        assert!(sources(&l).iter().all(|x| x.0 == -900.0));
        assert_ne!(l.kern.st.lock().await.rules()[0]["enabled"], json!(false));
    }
    // Nach dem Ende des Slots: abgeschaltet, es gilt der Netz-Standard.
    l.clock.advance(3_300_000);
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
    assert!(l.kern.st.lock().await.rules().iter().all(|r| r["enabled"] == json!(false)));
}

/// Der SoC-Stopp fragt nach demselben Fenster: Er greift auch in der Planstunde mit gleicher Uhrzeit.
#[tokio::test]
async fn soc_stopp_greift_im_slot_mit_gleicher_uhrzeit() {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true, "allowGridDischarge": true});
    c["schedule"]["rules"] = json!([{"id": "opt-2", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW",
        "value": -900, "stopSocPct": 70, "autoManaged": true, "start": "02:00", "end": "02:00", "planAt": NOON,
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 3_300_000}]);
    let l = lauf("sommerzeit-soc", c).await;
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert!(sources(&l).iter().all(|x| x.0 != -900.0), "unter dem Stopp-Ladestand nie entladen");
}

// ------------------------------------------------------------------------------------------------------------------
// „Akku halten“ mit veralteten Messwerten: der geschriebene Sollwert
// ------------------------------------------------------------------------------------------------------------------

/// Halte-Regel über die ganze Zeit; `extra` ergänzt Merkmale wie `reserveHold` oder `evPlanned`.
async fn halten_schreibt(name: &str, extra: Value, value: i64, pv: f64, load: f64, alt: Option<(&str, &str)>) -> Vec<(f64, String)> {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true});
    let mut regel = json!({"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true,
        "target": "gridSetpointW", "value": value, "start": "00:00", "end": "23:59"});
    for (k, v) in extra.as_object().expect("Objekt") {
        regel[k] = v.clone();
    }
    c["schedule"]["rules"] = json!([regel]);
    let l = lauf(name, c).await;
    let now = l.clock.now_ms();
    let mut v = json!({"soc": 60, "pvTotalW": pv, "pvAcW": pv, "selfConsumptionW": load,
        "fieldUpdatedAt": {"soc": now, "pvAcW": now, "selfConsumptionW": now}});
    if let Some((stempel, feld)) = alt {
        v[stempel][feld] = json!(now - 600_000);
    }
    l.victron.set(v);
    l.kern.evaluate_schedule().await;
    sources(&l)
}

#[tokio::test]
async fn halten_mit_altem_pv_wert_deckt_die_last_aus_dem_netz() {
    let halten = |w: f64| vec![(w, "eos_grid_hold".to_string())];
    let ohne = json!({});
    assert_eq!(halten_schreibt("h-frisch", ohne.clone(), 0, 0.0, 1500.0, None).await, halten(1450.0));
    assert_eq!(halten_schreibt("h-sonne", ohne.clone(), 0, 1000.0, 1500.0, None).await, halten(450.0));
    for (i, stempel) in ["fieldUpdatedAt", "fieldSourceAt"].into_iter().enumerate() {
        for (j, pv) in [0.0, 4000.0].into_iter().enumerate() {
            let pv_alt = Some((stempel, "pvAcW"));
            let got = halten_schreibt(&format!("h-pv-{i}-{j}"), ohne.clone(), 0, pv, 1500.0, pv_alt).await;
            assert_eq!(got, halten(1450.0), "PV alt ({stempel}, {pv} W): PV zählt 0");
        }
        let last_alt = Some((stempel, "selfConsumptionW"));
        let got = halten_schreibt(&format!("h-last-{i}"), ohne.clone(), 0, 0.0, 1500.0, last_alt).await;
        assert_eq!(got, halten(0.0), "Last alt ({stempel}): unbekannt wie bisher");
        let pv_alt = Some((stempel, "pvAcW"));
        // An der Reserve höchstens der geplante Bezug, sonst die Last bis auf den kleinen Abstand.
        let reserve = json!({"reserveHold": true});
        assert_eq!(halten_schreibt(&format!("h-res-{i}"), reserve.clone(), 800, 4000.0, 1500.0, pv_alt).await, halten(800.0));
        assert_eq!(halten_schreibt(&format!("h-res2-{i}"), reserve, 5000, 4000.0, 1500.0, pv_alt).await, halten(1450.0));
        let auto = json!({"evPlanned": true});
        assert_eq!(halten_schreibt(&format!("h-ev-{i}"), auto, 0, 4000.0, 1500.0, pv_alt).await, halten(500.0));
    }
}

/// Verbotenes Netzladen (Sungrow): Auch mit altem PV-Wert geht höchstens die Last abzüglich Abstand als Bezug ans Gerät.
#[tokio::test]
async fn netzladen_verboten_mit_altem_pv_wert_deckt_hoechstens_die_last() {
    let mut c = cfg();
    c["controlWrite"]["gridSetpointW"]["emulate"] = json!("sungrow-ems");
    c["schedule"]["rules"] = json!([hand(4000)]);
    let l = lauf("netzladen-pv-alt", c).await;
    let now = l.clock.now_ms();
    l.victron.set(json!({"soc": 60, "pvTotalW": 4000, "pvAcW": 4000, "selfConsumptionW": 1500,
        "fieldUpdatedAt": {"soc": now, "pvAcW": now - 600_000, "selfConsumptionW": now}}));
    l.kern.evaluate_schedule().await;
    let got = events(&l.kern, "grid_charge_capped_to_load");
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!((got[0]["cappedTo"].clone(), got[0]["pvW"].clone()), (json!(1200), json!(0)));
}

/// Wird der gedeckelte §14a-Wert abgelehnt (Netzladen nicht erlaubt), bleibt nicht der alte Sollwert stehen.
#[tokio::test]
async fn abgelehnter_paragraph14a_wert_wird_durch_den_netz_standard_ersetzt() {
    struct Deckel;
    impl dvhub_kern::regeltakt::ControlHooks for Deckel {
        fn p14a_battery_grid_w(&self) -> Option<f64> {
            Some(2000.0)
        }
    }
    let mut c = cfg();
    c["schedule"]["rules"] = json!([hand(4000)]);
    let l = lauf("p14a-abgelehnt", c).await;
    l.kern.set_hooks(Arc::new(Deckel));
    l.kern.ctx.state.writer(Slice::P14a).expect("p14a").set(json!({"active": true, "limitW": 4200}));
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    assert_eq!(sources(&l), vec![(-50.0, "default".into())]);
}

/// Der Ersatz für einen abgelehnten Wert speist bei negativem Preis nicht ein.
#[tokio::test]
async fn ersatz_fuer_abgelehnten_wert_haelt_den_negativpreisschutz_ein() {
    let mut c = cfg();
    c["schedule"]["defaultGridSetpointW"] = json!(-900);
    c["schedule"]["rules"] = json!([hand(4000)]);
    c["dvControl"]["negativePriceProtection"] = json!({"enabled": true, "gridSetpointW": -40});
    let l = lauf("ersatz-negativpreis", c).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-5.0)));
    live(&l, json!({"soc": 60, "pvTotalW": 0, "selfConsumptionW": 1000}));
    l.kern.evaluate_schedule().await;
    let got = sources(&l);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got, vec![(-40.0, "negative_price_protection".into())]);
}

/// Gerechnete Hauslast (PV + Netz − Akku) und ein alter PV-Wert: „Last − PV“ ist Netz − Akkuladung. Im geschlossenen Kreis
/// (der Akku folgt dem Netz-Sollwert) bleibt der Sollwert über viele Takte ruhig.
#[tokio::test]
async fn halten_mit_gerechneter_last_und_altem_pv_wert_deckt_die_netto_last() {
    // (Name, PV, Last, Akku-Stand vorab: Netz-Sollwert davor, Akku frisch, Zähler frisch, Sollwert)
    for (name, pv, load, akku_frisch, zaehler_frisch, soll) in [
        ("nacht", 0.0, 1500.0, true, true, 1450.0),
        ("sonne", 1000.0, 1500.0, true, true, 450.0),
        ("ueberschuss", 4000.0, 1500.0, true, true, 0.0),
        ("akku-alt", 0.0, 1500.0, false, true, 0.0),
        ("zaehler-alt", 0.0, 1500.0, true, false, 0.0),
    ] {
        let mut c = cfg();
        c["optimizer"] = json!({"enabled": true});
        c["schedule"]["rules"] = json!([{"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true,
            "target": "gridSetpointW", "value": 0, "start": "00:00", "end": "23:59"}]);
        let l = lauf(&format!("h-bilanz-{name}"), c).await;
        // Zu Beginn versorgt der Akku das Haus (Netz 0).
        let mut netz = 0.0_f64;
        for takt in 0..8 {
            let now = l.clock.now_ms();
            let akku = netz + pv - load;
            let alt = now - 600_000;
            l.victron.set(json!({"soc": 60, "pvTotalW": pv, "pvPowerW": pv, "selfConsumptionW": load,
                "selfConsumptionDerived": true, "batteryPowerW": akku,
                "gridImportW": netz.max(0.0), "gridExportW": (-netz).max(0.0),
                "fieldUpdatedAt": {"soc": now, "pvPowerW": alt, "selfConsumptionW": alt,
                    "batteryPowerW": if akku_frisch { now } else { alt }}}));
            l.meter.set(json!({"ok": true, "updatedAt": if zaehler_frisch { now } else { alt }, "grid_total_w": netz}));
            l.kern.evaluate_schedule().await;
            for (w, quelle) in sources(&l) {
                assert_eq!((w, quelle.as_str()), (soll, "eos_grid_hold"), "{name} Takt {takt}");
                netz = w;
            }
            assert_eq!(netz, soll, "{name} Takt {takt}");
            l.clock.advance(31_000);
        }
    }
}

/// Nur das eine alte PV-Feld zählt 0 W, die frischen Teile der PV rechnen weiter.
#[tokio::test]
async fn halten_laesst_nur_das_alte_pv_feld_weg() {
    for (name, alt, soll) in [("ac", "acPvL1W", 1950.0), ("dc", "pvPowerW", 3950.0), ("ac-summe", "pvAcW", 1950.0)] {
        let mut c = cfg();
        c["optimizer"] = json!({"enabled": true});
        c["schedule"]["rules"] = json!([{"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true,
            "target": "gridSetpointW", "value": 0, "start": "00:00", "end": "23:59"}]);
        let l = lauf(&format!("h-feld-{name}"), c).await;
        let now = l.clock.now_ms();
        let mut v = json!({"soc": 60, "pvTotalW": 4000, "pvPowerW": 3000, "pvAcW": 1000, "acPvL1W": 1000, "selfConsumptionW": 5000,
            "fieldUpdatedAt": {"soc": now, "pvPowerW": now, "pvAcW": now, "acPvL1W": now, "selfConsumptionW": now}});
        v["fieldUpdatedAt"][alt] = json!(now - 600_000);
        l.victron.set(v);
        l.kern.evaluate_schedule().await;
        assert_eq!(sources(&l), vec![(soll, "eos_grid_hold".to_string())], "{name}");
    }
}
