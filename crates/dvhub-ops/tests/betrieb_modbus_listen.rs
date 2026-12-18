//! Der Dienst `vpn` meldet einen Hörer `vpn` auf `ctx.ports.modbus_listen` an (Node
//! `server.js:1613` `ctx.onModbusListen`). `dvhub-iface` meldet nach jedem `listen` den gewünschten und
//! den tatsächlichen Port; `on_listen(req, port, fallback)` ruft dann `set_modbus_redirect({ fromPort: req,
//! toPort: port })` auf bzw. hebt die Umleitung auf (`fallback = false`).

use dvhub_core::ports::ModbusListen;
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_ops::vpn_manager;
use serde_json::{Value, json};
use std::sync::Arc;

fn mk(cfg: Value) -> Ctx {
    let mut l = dvhub_core::empty_config("/x/config.json");
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests("/x"))
}

/// Bis zum Eintreffen des Umleitungswunsches warten (Hörer-Aufruf läuft per `tokio::spawn`).
async fn wait_redirect(m: &vpn_manager::VpnManager) -> Value {
    let mut st = m.status();
    for _ in 0..400 {
        if st["modbusRedirect"]["fromPort"].is_number() {
            return st["modbusRedirect"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        st = m.status();
    }
    st["modbusRedirect"].clone()
}

#[tokio::test]
async fn hoerer_vpn_setzt_modbus_umleitung() {
    vpn_manager::install_global(None);
    let ctx = mk(json!({}));
    // Ausgangszustand: kein Hörer – rot, solange `VpnDienst` nichts einträgt.
    assert!(ctx.ports.modbus_listen.names().is_empty(), "Vorher kein Hörer");

    let svc = Arc::new(vpn_manager::VpnDienst::default());
    svc.clone().start(ctx.clone()).await.expect("vpn");
    assert!(ctx.ports.modbus_listen.names().iter().any(|n| n == "vpn"), "{:?}", ctx.ports.modbus_listen.names());

    // `dvhub-iface` meldet: gewünscht 502, tatsächlich gelauscht 1502 (Ersatzport) → Umleitung 502 → 1502.
    for l in ctx.ports.modbus_listen.all() {
        ModbusListen::on_listen(l.as_ref(), 502, 1502, true);
    }
    let m = vpn_manager::global().expect("manager");
    let r = wait_redirect(&m).await;
    assert_eq!(r["fromPort"], json!(502), "{r}");
    assert_eq!(r["toPort"], json!(1502), "{r}");

    svc.stop().await;
    vpn_manager::install_global(None);
}
