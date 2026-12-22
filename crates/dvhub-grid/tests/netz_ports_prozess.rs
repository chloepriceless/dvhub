//! Ports, die `dvhub-grid` in `services()` einsetzt, im Prozess:
//!
//! - `ctx.ports.grid.cap_w(id)` = Netzanschluss-Deckel des Wächters je Gerät, mit den Geräte-Quellen über die
//!   Kern-Ports (`vehicle_view.evcc_status`, `evcc_bridge`). Soll aus Node
//!   `test/grid-connection-wallbox-always.test.js` @84694cce (Tests 1 und 2: Grenze 29 kW → Ziel 28 kW, Bezug 32 kW,
//!   ladender Ladepunkt 11 kW → Deckel 7000 W).
//! - `ctx.ports.p14a_view.limits_known()` = Node `ctx.p14a.limitsKnown()` (vor dem ersten `update()` `false`).
//! - `ctx.ports.grid_storage` eingesetzt.
//! - `ctx.ports.planning_battery` bleibt frei (die Mehr-GX-Sicht setzt `serve::wire_planning` hinter Sungrow ein).
//! - `GridHooks::planning_soc_pct/planning_min_soc_pct` mit Folge-GX (Node `multi-gx/planning.js`), `floor_stop_restore`.

use dvhub_core::ports::{EvccBridgePort, VehicleView};
use dvhub_core::{Ctx, Paths, Slice, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;

struct Evcc(Value);
impl VehicleView for Evcc {
    fn evcc_status(&self) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// Brücke vorhanden (Node `ctx.eosEvccBridge` gesetzt), sonst alles Vorgabe.
struct Bruecke;
impl EvccBridgePort for Bruecke {}

fn ctx(name: &str, cfg: &Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-ports-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir))
}

fn lp(id: u32, w: f64) -> Value {
    json!({"id": id, "mode": "pv", "charging": w > 0.0, "connected": true, "chargePowerW": w, "minCurrentA": 6,
        "maxCurrentA": 16, "phasesActive": 3})
}

/// Node `guardFor({loadpoints, importW: 32000})` + zwei `tick()`; Rückgabe = `ctx.ports.grid` nach dem Takt.
fn guard_for(name: &str, loadpoints: Value) -> Ctx {
    let cfg = json!({"gridConnection": {"limitKw": 29}, "evcc": {"url": "http://evcc.local:7070"}, "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11000}});
    let x = ctx(name, &cfg);
    let t = x.clock.now_ms();
    x.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": -32000}));
    x.ports
        .vehicle_view
        .install(Arc::new(Evcc(json!({"url": "http://evcc.local:7070", "lastPolledAt": t, "lastError": null, "loadpoints": loadpoints}))));
    x.ports.evcc_bridge.install(Arc::new(Bruecke));
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Netz");
    n.gc.poll_tick(&x);
    n.gc.poll_tick(&x);
    x
}

#[test]
fn deckel_je_geraet_ueber_den_port_wie_node() {
    let x = guard_for("wb", json!([lp(1, 11000.0)]));
    assert_eq!(x.ports.grid.get().cap_w("wallbox"), Some(7000.0), "32 − 28 = 4 kW von der Wallbox");

    let x = guard_for("lp2", json!([lp(1, 0.0), lp(2, 11000.0)]));
    assert_eq!(x.ports.grid.get().cap_w("wallbox:evcc:2"), Some(7000.0));
    assert_eq!(x.ports.grid.get().cap_w("wallbox"), None, "Ladepunkt 1 lädt nicht");
}

#[test]
fn p14a_sicht_netzspeicher_und_planungsakku() {
    let cfg = json!({"updateChannel": "dev", "optimizer": {"batteryCapacityWh": 10000},
        "multiGx": {"enabled": true, "batteryCapacityWh": 10000, "minSocPct": 20}});
    let x = ctx("sicht", &cfg);
    x.state.writer(Slice::MultiGx).expect("multiGx").set(json!({"online": true, "socPct": 80, "minSocPct": 30}));
    x.state.writer(Slice::Victron).expect("victron").set(json!({"soc": 40}));
    let _ = dvhub_grid::services(&x);

    assert!(!x.ports.p14a_view.get().limits_known(), "vor dem ersten update() unbekannt (Node limitsKnown)");
    let gs = x.ports.grid_storage.get().grid_storage_series(&cfg, &[], 0.0).expect("Netzspeicher-Port eingesetzt");
    assert_eq!(gs["gridStorage"], json!({"standbyW": 100, "standbySource": "fallback", "samples": 0}));
    assert!(
        x.ports.planning_battery.get().planning_battery().is_none(),
        "P04 setzt planning_battery nicht selbst (WUNSCH-P04-9: Rückfall in serve::wire_planning)"
    );
    let direkt = dvhub_grid::multi_gx_planning::PlanningView(x.clone());
    assert!(dvhub_core::ports::PlanningBatteryView::planning_battery(&direkt).is_some(), "die Sicht selbst liefert");

    let hooks = x.ports.grid_hooks.get();
    assert_eq!(hooks.planning_soc_pct(&json!({"soc": 40})), Some(json!(60)), "(40·10 + 80·10) / 20");
    assert_eq!(hooks.planning_soc_pct(&json!({"soc": 50})), Some(json!(65)), "victron des Aufrufers zählt");
    assert_eq!(hooks.planning_min_soc_pct(10.0), 20.0, "(10·10 + 30·10) / 20");
    assert!(!hooks.floor_stop_restore(0.0), "ohne Übergabe kein Rückschreiben");
}

struct Lizenz(bool);
impl dvhub_core::ports::LicenseView for Lizenz {
    fn status(&self) -> dvhub_core::ports::LicenseStatus {
        dvhub_core::ports::LicenseStatus { pro: self.0, ..Default::default() }
    }
}

/// Weitergabe über die Brücke ohne evcc-Adresse hängt an `licenseService.isProActive()`. Soll aus Node (Sonde 08.12.,
/// `createGridConnectionGuard` mit `eosOptimizeEv`/`evEvccControl`, evcc ohne URL, Ladepunkt 1 mit 11 kW, Bezug 32 kW):
/// Pro → Deckel 7000 W, ohne Pro → kein Deckel.
#[test]
fn bruecke_nur_mit_pro_wie_node() {
    for (pro, soll) in [(true, Some(7000.0)), (false, None)] {
        let cfg = json!({"gridConnection": {"limitKw": 29}, "evcc": {"url": ""}, "wallbox": {"type": "evcc"},
            "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11000}});
        let mut x = ctx(&format!("pro-{pro}"), &cfg);
        x.license = Arc::new(Lizenz(pro));
        let t = x.clock.now_ms();
        x.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": -32000}));
        x.ports
            .vehicle_view
            .install(Arc::new(Evcc(json!({"url": "", "lastPolledAt": t, "lastError": null, "loadpoints": [lp(1, 11000.0)]}))));
        x.ports.evcc_bridge.install(Arc::new(Bruecke));
        let _ = dvhub_grid::services(&x);
        let n = dvhub_grid::netz::lookup(&x).expect("Netz");
        n.gc.poll_tick(&x);
        n.gc.poll_tick(&x);
        assert_eq!(x.ports.grid.get().cap_w("wallbox"), soll, "Pro = {pro}");
    }
}

struct Sync(Arc<std::sync::atomic::AtomicUsize>);
#[async_trait::async_trait]
impl dvhub_core::ports::EosConfigSync for Sync {
    async fn sync(&self) -> Value {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Value::Null
    }
}

/// Geänderte Netzanschluss-Grenze → EOS neu abgleichen (Node grid-connection/index.js 1518–1522). Soll aus Node
/// (Sonde 08.12.): zwei Takte mit 29 kW → 0 Abgleiche, Grenze 30 kW, ein Takt → 1.
#[tokio::test]
async fn eos_abgleich_bei_geaenderter_grenze_wie_node() {
    let cfg = json!({"gridConnection": {"limitKw": 29}});
    let x = ctx("eos-sync", &cfg);
    let t = x.clock.now_ms();
    x.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": -1000}));
    let n_sync = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    x.ports.eos_config_sync.install(Arc::new(Sync(Arc::clone(&n_sync))));
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Netz");
    n.gc.poll_tick(&x);
    n.gc.poll_tick(&x);
    tokio::task::yield_now().await;
    let start = n_sync.load(std::sync::atomic::Ordering::SeqCst);
    let mut c = (*x.config.current()).clone();
    c.effective_config = json!({"gridConnection": {"limitKw": 30}});
    c.raw_config = c.effective_config.clone();
    x.config.publish(c);
    n.gc.poll_tick(&x);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!((start, n_sync.load(std::sync::atomic::Ordering::SeqCst)), (0, 1));
}

/// Brücke, die `apply()` zählt (Node-Test „Brücke setzt den Deckel durch“, `applied.length >= 1`).
struct ZaehlBruecke(Arc<std::sync::atomic::AtomicUsize>);
#[async_trait::async_trait]
impl EvccBridgePort for ZaehlBruecke {
    async fn apply(&self) -> Value {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        json!({"ok": true})
    }
}

/// Sicherheitsrelevant: ein neuer Wallbox-Deckel geht **im selben Takt** über
/// `evcc_bridge.apply()` an die Wallbox (Node grid-connection/index.js 1452, `tick({force:true})`), nicht erst im
/// nächsten 30-s-Takt der Brücke. Soll aus Node `test/grid-connection-wallbox-always.test.js` Test 1.
#[tokio::test]
async fn neuer_wallbox_deckel_geht_sofort_an_die_bruecke() {
    let cfg = json!({"gridConnection": {"limitKw": 29}, "evcc": {"url": "http://evcc.local:7070"}, "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11000}});
    let x = ctx("apply", &cfg);
    let t = x.clock.now_ms();
    x.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": -32000}));
    x.ports.vehicle_view.install(Arc::new(Evcc(
        json!({"url": "http://evcc.local:7070", "lastPolledAt": t, "lastError": null, "loadpoints": [lp(1, 11000.0)]}),
    )));
    let n_apply = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    x.ports.evcc_bridge.install(Arc::new(ZaehlBruecke(Arc::clone(&n_apply))));
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Netz");
    n.gc.poll_tick(&x);
    n.gc.poll_tick(&x);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(x.ports.grid.get().cap_w("wallbox"), Some(7000.0));
    assert!(n_apply.load(std::sync::atomic::Ordering::SeqCst) >= 1, "Deckel nicht sofort an die Wallbox");
}

/// Heizstab-Regler mit Status (Node `ctx.mypvRegulator.getStatus()`).
struct Regler(Value);
impl dvhub_core::ports::HeaterHalt for Regler {
    fn status(&self) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// Mit Regler-Status ist der Heizstab ein Gerät des Wächters und bekommt einen Deckel
/// (`heater:<id>`); ohne Regler (Vorgabe) nicht. Eine Override-Ladung der Brücke liest der Wächter über den Port.
#[test]
fn heizstab_mit_regler_bekommt_einen_deckel() {
    let cfg = json!({"gridConnection": {"limitKw": 29},
        "devices": [{"id": "h1", "name": "Heizstab", "kind": "modulating", "endpoint": {"type": "mypv"}, "plan": {"maxPowerW": 6000}}]});
    let lauf = |name: &str, regler: bool| {
        let x = ctx(name, &cfg);
        let t = x.clock.now_ms();
        x.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": -32000}));
        if regler {
            x.ports.heater_halt.install(Arc::new(Regler(json!({"h1": {"powerW": 6000, "setpointW": 6000}}))));
        }
        let _ = dvhub_grid::services(&x);
        let n = dvhub_grid::netz::lookup(&x).expect("Netz");
        n.gc.poll_tick(&x);
        n.gc.poll_tick(&x);
        x.ports.grid.get().cap_w("heater:h1")
    };
    assert_eq!(lauf("heizstab-ohne", false), None, "ohne Regler kein Heizstab-Gerät");
    let cap = lauf("heizstab-mit", true);
    assert!(cap.is_some_and(|w| w < 6000.0), "Heizstab mit Regler begrenzt: {cap:?}");
}

/// 1.1.1, wie §14a: Wärmepumpe, Heizstab und fest angeschlossene Geräte an evcc sind keine Ladepunkte, auch nicht als gewählter
/// Ladepunkt.
#[test]
fn waermepumpe_an_evcc_ist_kein_ladepunkt() {
    for merkmal in ["heating", "integratedDevice"] {
        let heiz = |mut l: Value| {
            l[merkmal] = json!(true);
            l
        };
        let x = guard_for(&format!("wp2-{merkmal}"), json!([lp(1, 0.0), heiz(lp(2, 11000.0))]));
        assert_eq!(x.ports.grid.get().cap_w("wallbox:evcc:2"), None, "{merkmal}");
        let x = guard_for(&format!("wp1-{merkmal}"), json!([heiz(lp(1, 11000.0))]));
        assert_eq!(x.ports.grid.get().cap_w("wallbox"), None, "{merkmal}, gewählt");
    }
}
