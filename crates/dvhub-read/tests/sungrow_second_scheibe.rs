//! Scheibe `sungrowSecond` (Node `ctx.state.sungrowSecond` aus `services/inverter/sungrow-second.js` @ 84694cce):
//! `dvhub-read` schreibt sie (Absprache `dvhub-read`/`dvhub-sungrow`, `dvhub`), der Leser läuft einmal je Dienst. Erwartung wörtlich aus Node 22
//! (`createSungrowSecond(ctx).start()` bzw. `tick()` ohne zweiten WR), ohne `health` (A-P05-36) und `updatedAt`.

use dvhub_core::{Ctx, Service, Slice};
use dvhub_read::victron_gx_devices::SharedReader;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn node(reason: &str) -> Value {
    json!({"enabled":false,"online":null,"host":null,"batteryPowerW":null,"pvPowerW":null,"socPct":null,"bdcRatedW":null,
        "maxChargeWDevice":null,"maxDischargeWDevice":null,"batteryCapacityLimitWh":null,"maxSocPctDevice":null,
        "minSocPctDevice":null,"runningState":null,"runningStateText":null,"emergencyCharge":false,"aggregate":false,
        "tickMs":5000,"errors":0,"reason":reason})
}

fn ohne_zeit(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        assert!(o.remove("updatedAt").and_then(|u| u.as_i64()).is_some_and(|u| u > 0), "updatedAt fehlt: {o:?}");
    }
    v
}

#[tokio::test]
async fn scheibe_sungrow_second_wie_node() {
    let mut cfg = dvhub_core::empty_config("/nicht/da/config.json");
    cfg.effective_config = json!({"manufacturer": "victron", "victron": {"host": "127.0.0.1", "port": 9, "unitId": 100}});
    let c = Ctx::for_tests(cfg, Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests("/tmp/p05-sungrow-second"));
    let svc = Arc::new(dvhub_read::poller_service::PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    // `start()` veröffentlicht sofort.
    let mut st = c.state.get(Slice::SungrowSecond).as_ref().clone();
    for _ in 0..50 {
        if !st.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        st = c.state.get(Slice::SungrowSecond).as_ref().clone();
    }
    assert_eq!(ohne_zeit(&st), node("starting"));
    // Erster Takt nach 5 s (`setInterval`), ohne zweiten WR `not_configured`.
    tokio::time::sleep(Duration::from_millis(5_400)).await;
    assert_eq!(ohne_zeit(&c.state.get(Slice::SungrowSecond)), node("not_configured"));
    svc.stop().await;
}
