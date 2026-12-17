//! Dienst der zweiten GX im Prozess: liest über den Port `register_read` mit eigenem Ziel (Host/Port der zweiten
//! GX, Unit 100, FC 4: 843/842/2901/820) und veröffentlicht die Scheibe `multiGx`. Das Test-Tor (`ReadOnlyGate`)
//! nimmt den Schreibvorgang nicht an → Schreibfehler wie Node (`multi_gx_write_error`), Anlage gilt nach dem ersten
//! Fehler noch nicht als offline.

use async_trait::async_trait;
use dvhub_core::ports::{PortResult, RegisterRead, RegisterReadRequest};
use dvhub_core::{Ctx, Paths, Slice, SystemClock};
use serde_json::json;
use std::sync::{Arc, Mutex};

struct FakeGx(Mutex<Vec<(String, u16, u8, u16, u16)>>);

#[async_trait]
impl RegisterRead for FakeGx {
    async fn read(&self, r: RegisterReadRequest) -> PortResult<Vec<u16>> {
        let t = r.target.clone().expect("eigenes Ziel");
        self.0.lock().expect("lock").push((t.host, t.port, r.fc, r.address, r.quantity));
        Ok(match r.address {
            843 => vec![64],
            842 => vec![u16::MAX - 1499],
            2901 => vec![150],
            _ => vec![0, 0, 0],
        })
    }
}

#[tokio::test(start_paused = true)]
async fn liest_zweite_gx_und_veroeffentlicht() {
    let dir = std::env::temp_dir().join(format!("p04-mg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({"updateChannel": "dev", "multiGx": {"enabled": true, "host": "192.0.2.9", "batteryCapacityWh": 10000,
        "maxChargeW": 5000, "maxDischargeW": 5000}});
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    let gx = Arc::new(FakeGx(Mutex::new(vec![])));
    ctx.ports.register_read.install(gx.clone());
    let svc = dvhub_grid::services(&ctx).into_iter().find(|s| s.name() == "multi_gx").expect("Dienst");
    svc.start(ctx.clone()).await.expect("start");
    tokio::time::sleep(std::time::Duration::from_millis(5100)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let reads = gx.0.lock().expect("lock").clone();
    assert_eq!(
        reads.iter().map(|r| (r.0.as_str(), r.1, r.2, r.3, r.4)).collect::<Vec<_>>(),
        vec![("192.0.2.9", 502, 4, 843, 1), ("192.0.2.9", 502, 4, 842, 1), ("192.0.2.9", 502, 4, 2901, 1), ("192.0.2.9", 502, 4, 820, 3)]
    );
    let s = ctx.state.get(Slice::MultiGx);
    assert_eq!((s["enabled"].clone(), s["minSocPct"].clone(), s["errors"].clone()), (json!(true), json!(15), json!(1)));
    assert_eq!(s["online"], json!(false), "nach einem Schreibfehler noch nicht online");
}
