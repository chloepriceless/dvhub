//! Verdrahtung der Wallbox-Seite am `Ctx` (Node `server.js` @84694cce: `buildWallboxAdapter`,
//! `wallboxAdapterCache`, `createChargerStatusPoller`, `createMainWallbox`, `createOcppServer` + `reconcile` alle 15 s,
//! `createEvccIntegration` + Abfragetakt).
//!
//! Der Dienst [`WallboxService`] baut den Hub, setzt `ctx.ports.wallbox` ([`DeviceWallboxPort`]) ein, startet die
//! Takte und beantwortet die Routen über den Bus ([`BUS_TARGET`]).
//!
//! Aus den Ports: EEBUS-Wallbox über `ctx.ports.eebus` (`dvhub-iface`), `findUnit` des Victron-GX über `ctx.ports.victron_gx`
//! (`dvhub-read`), EOS-Brücke über `ctx.ports.evcc_bridge` (`dvhub-ev`).

use async_trait::async_trait;
use dvhub_core::events::Severity;
use dvhub_core::{Ctx, Service};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::evcc_integration::{EvccApi, EvccIntegration, PushLog};
use crate::ocpp::OcppApi;
use crate::ocpp_server::{OcppDeps, OcppServer};
use crate::wallbox_adapter_cache::AdapterCache;
use crate::wallbox_adapters::{self as wa, Settings, VictronDeps};
use crate::wallbox_charger_status::{CHARGER_STATUS_INTERVAL_MS, ChargerStatusPoller, ChargerStatusView};
use crate::wallbox_ctx::CtxIo;
use crate::wallbox_io::{ChargerRef, Io};
use crate::wallbox_main_wallbox::{BridgeGetter, MainWallbox, MainWallboxDeps, bridge_from_ports};
use crate::wallbox_port::DeviceWallboxPort;
use crate::wallbox_victron_host::{unsupported_profile_ids, victron_wallbox_blocked};
use crate::*;

pub struct WallboxHub {
    pub io: Io,
    pub evcc: Arc<EvccIntegration>,
    pub ocpp: Arc<OcppServer>,
    pub cache: Arc<AdapterCache<dyn crate::wallbox_io::Charger>>,
    pub charger_status: Arc<ChargerStatusPoller>,
    pub main: Arc<MainWallbox>,
    /// EOS-Brücke (`dvhub-ev`) aus `ctx.ports.evcc_bridge`, je Aufruf gelesen.
    pub bridge: BridgeGetter,
}

type CfgFn = Arc<dyn Fn() -> Value + Send + Sync>;

fn sub(cfg: &CfgFn, ptr: &'static str) -> Settings {
    let c = Arc::clone(cfg);
    Arc::new(move || c().pointer(ptr).cloned().unwrap_or(Value::Null))
}

/// `buildWallboxAdapter(type)`.
pub fn build_adapter(
    t: &str,
    cfg: &CfgFn,
    io: &Io,
    ocpp: &Arc<OcppServer>,
    unsupported: &Arc<dyn Fn() -> Option<std::collections::BTreeSet<String>> + Send + Sync>,
    ports: &dvhub_core::ports::Ports,
) -> Option<ChargerRef> {
    let io = Arc::clone(io);
    let s = |p: &'static str| sub(cfg, p);
    Some(match t {
        "openevse" => wa::create_openevse_adapter(s("/wallbox/openevse"), io),
        "goe" => wa::create_goe_adapter(s("/wallbox/goe"), io),
        "wattpilot" => wallbox_wattpilot::create_wattpilot_adapter(s("/wallbox/wattpilot"), io),
        "victron" => {
            let (c1, c2, u) = (Arc::clone(cfg), Arc::clone(cfg), Arc::clone(unsupported));
            wa::create_victron_evcs_adapter(
                s("/wallbox/victron"),
                VictronDeps {
                    io: Some(io),
                    victron: Arc::new(move || c1().get("victron").cloned().unwrap_or(Value::Null)),
                    is_blocked: Arc::new(move || victron_wallbox_blocked(&c2(), u().as_ref())),
                    // Node `ctx.victronGx.findUnit(kind)` über `ctx.ports.victron_gx` (`dvhub-read`).
                    find_unit: {
                        let gx = ports.victron_gx.clone();
                        Arc::new(move |k| gx.get().find_unit(k))
                    },
                },
            )
        }
        "eebus" => crate::wallbox_eebus_wallbox::create_eebus_wallbox_adapter(s("/wallbox/eebus"), io, {
            // Node `ctx.eebus` über `ctx.ports.eebus` (`dvhub-iface`).
            let e: Arc<dyn crate::wallbox_eebus_wallbox::EebusWallboxApi> =
                Arc::new(crate::wallbox_eebus_wallbox::PortEebus(ports.eebus.clone()));
            Arc::new(move || Some(Arc::clone(&e)))
        }),
        "charx" => wallbox_charx::create_charx_adapter(s("/wallbox/charx"), io),
        "warp" => wallbox_warp::create_warp_adapter(s("/wallbox/warp"), io),
        "phoenix" => wallbox_phoenix::create_phoenix_adapter(s("/wallbox/phoenix"), io),
        "em2go" => wallbox_em2go::create_em2go_adapter(s("/wallbox/em2go"), io),
        "daheimladen" => wallbox_em2go::create_daheimladen_adapter(s("/wallbox/daheimladen"), io),
        "schneider" => wallbox_schneider::create_schneider_adapter(s("/wallbox/schneider"), io),
        "smartevse" => wallbox_smartevse::create_smartevse_adapter(s("/wallbox/smartevse"), io),
        "nexblue" => wallbox_nexblue::create_nexblue_adapter(s("/wallbox/nexblue"), io),
        "smartwb" => wallbox_smartwb::create_smartwb_adapter(s("/wallbox/smartwb"), io),
        "abl" => wallbox_abl::create_abl_adapter(s("/wallbox/abl"), io),
        "nrgkick" => wallbox_nrgkick::create_nrgkick_adapter(s("/wallbox/nrgkick"), io),
        "peblar" => wallbox_peblar::create_peblar_adapter(s("/wallbox/peblar"), io),
        "salia" => wallbox_salia::create_salia_adapter(s("/wallbox/salia"), io),
        "bender" => wallbox_bender::create_bender_adapter(s("/wallbox/bender"), io),
        "heidelberg" => wallbox_heidelberg::create_heidelberg_adapter(s("/wallbox/heidelberg"), io),
        "keba" => wallbox_keba::create_keba_adapter(s("/wallbox/keba"), io),
        "ocpp" => {
            let srv: Arc<dyn OcppApi> = Arc::clone(ocpp) as Arc<dyn OcppApi>;
            crate::ocpp::create_ocpp_adapter(s("/wallbox/ocpp"), io, Arc::new(move || Some(Arc::clone(&srv))))
        }
        "openwb" => wallbox_openwb::create_openwb_adapter(s("/wallbox/openwb"), io, None),
        _ => return None,
    })
}

impl WallboxHub {
    pub fn new(ctx: &Ctx, io: Io) -> Arc<Self> {
        let c = ctx.config.clone();
        let cfg: CfgFn = Arc::new(move || c.current().effective_config.clone());
        let ev = ctx.events.clone();
        let log: PushLog = Arc::new(move |e: &str, d: Value| ev.push(e, d, Severity::Info));
        let profiles = ctx.paths.profiles_dir.clone();
        let unsupported: Arc<dyn Fn() -> Option<std::collections::BTreeSet<String>> + Send + Sync> =
            Arc::new(move || unsupported_profile_ids(&profiles));
        // Node `ctx.getCfg().evcc`: die evcc-Anbindung liest ihren Abschnitt, nicht die ganze Konfiguration.
        let evcc_cfg: CfgFn = {
            let c = Arc::clone(&cfg);
            Arc::new(move || c().get("evcc").cloned().unwrap_or(Value::Null))
        };
        let evcc = EvccIntegration::new(evcc_cfg, Arc::clone(&io), Arc::clone(&log));
        let (c2, io2, cs, clock) = (Arc::clone(&cfg), Arc::clone(&io), ctx.ports.control_state.clone(), Arc::clone(&ctx.clock));
        let ocpp = OcppServer::new(OcppDeps {
            cfg: Arc::new(move || c2().get("ocpp").cloned().unwrap_or(Value::Null)),
            log: Arc::clone(&log),
            io: Arc::clone(&io),
            paused: Arc::new(move || io2.halted() || cs.get().flags().paused_at_ms.is_some()),
            now_ms: Arc::new(move || clock.now_ms()),
            call_timeout_ms: 15_000,
        });
        let (c3, io3, o3, u3) = (Arc::clone(&cfg), Arc::clone(&io), Arc::clone(&ocpp), Arc::clone(&unsupported));
        let c4 = Arc::clone(&cfg);
        let ports = ctx.ports.clone();
        let cache = Arc::new(AdapterCache::new(
            move |t| build_adapter(t, &c3, &io3, &o3, &u3, &ports),
            move |t| {
                let c = c4();
                if t == "ocpp" {
                    json!({"wb": c.pointer("/wallbox/ocpp"), "ocpp": c.get("ocpp")})
                } else {
                    c.get("wallbox").and_then(|w| w.get(t)).cloned().unwrap_or(Value::Null)
                }
            },
        ));
        let k1 = Arc::clone(&cache);
        let get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync> = Arc::new(move |t| k1.get(t));
        let charger_status = ChargerStatusPoller::new(Arc::clone(&cfg), Arc::clone(&get_adapter), Arc::clone(&ctx.clock));
        let bridge = bridge_from_ports(&ctx.ports);
        let main = MainWallbox::new(MainWallboxDeps {
            cfg: Arc::clone(&cfg),
            evcc: Some(Arc::clone(&evcc) as Arc<dyn EvccApi>),
            charger_status: Some(Arc::clone(&charger_status) as Arc<dyn ChargerStatusView>),
            get_adapter: Arc::clone(&get_adapter),
            // EOS-Brücke (`dvhub-ev`) aus `ctx.ports.evcc_bridge`; ohne sie direkt.
            get_bridge: Arc::clone(&bridge),
            io: Arc::clone(&io),
            unsupported_profiles: unsupported,
        });
        Arc::new(Self { io, evcc, ocpp, cache, charger_status, main, bridge })
    }

    pub fn port(self: &Arc<Self>, ctx: &Ctx) -> DeviceWallboxPort {
        let c = ctx.config.clone();
        let k = Arc::clone(&self.cache);
        let profiles = ctx.paths.profiles_dir.clone();
        DeviceWallboxPort {
            unsupported: Arc::new(move || unsupported_profile_ids(&profiles)),
            main: Arc::clone(&self.main),
            cfg: Arc::new(move || c.current().effective_config.clone()),
            get_adapter: Arc::new(move |t| k.get(t)),
            io: Arc::clone(&self.io),
            evcc: Some(Arc::clone(&self.evcc) as Arc<dyn EvccApi>),
            charger_status: Some(Arc::clone(&self.charger_status) as Arc<dyn ChargerStatusView>),
            bridge: Arc::clone(&self.bridge),
        }
    }
}

/// Bus-Ziel der Wallbox-Seite (Routen fragen hierüber, Node `ctx.ocppServer` usw.).
pub const BUS_TARGET: &str = "wallbox";

/// Befehle am Bus: `ocpp_status` (Node `ctx.ocppServer.status()`), `main_state` (`ctx.mainWallbox.state()`),
/// `set_mode` (Node `ctx.mainWallbox.setMode(mode, loadpoint)`, Nutzlast `{mode, loadpoint}`; die Handy-App und der
/// MQTT-Befehl `ev/mode` rufen es; geschrieben wird nur über [`crate::wallbox_main_wallbox::MainWallbox::set_mode`],
/// also durch die Brücke und das Tor).
pub async fn handle(hub: &WallboxHub, name: &str, payload: &Value) -> Result<Value, dvhub_core::bus::CommandError> {
    match name {
        "ocpp_status" => Ok(hub.ocpp.status()),
        "main_state" => Ok(hub.main.state()),
        "set_mode" => {
            let mode = payload.get("mode").and_then(Value::as_str).unwrap_or_default();
            let lp = payload.get("loadpoint").and_then(Value::as_f64);
            Ok(hub.main.set_mode(mode, lp).await)
        }
        // Node `ctx.directWallboxAdapter(type).status()` (Integrationsseite `wallbox.live`): nur die eingerichtete Box.
        "live_status" => {
            let t = payload.get("type").and_then(Value::as_str).unwrap_or_default();
            Ok(match hub.cache.get(t) {
                Some(a) if a.is_configured() => {
                    tokio::time::timeout(std::time::Duration::from_secs(5), a.status(false)).await.unwrap_or(Value::Null)
                }
                _ => Value::Null,
            })
        }
        // Node `ctx.ocppServer.list()`.
        "ocpp_list" => Ok(Value::Array(hub.ocpp.list_view())),
        other => Err(dvhub_core::bus::CommandError::UnknownCommand(other.to_string())),
    }
}

async fn every(
    sd: dvhub_core::service::ShutdownSignal,
    ms: impl Fn() -> u64,
    mut f: impl FnMut() -> futures_util::future::BoxFuture<'static, ()>,
) {
    loop {
        f().await;
        tokio::select! {
            () = sd.wait() => break,
            () = tokio::time::sleep(std::time::Duration::from_millis(ms())) => {}
        }
    }
}

/// Dienst „wallbox“: Hub bauen, Port einsetzen, Takte starten (OCPP-Abgleich 15 s, Box-Abfrage 15 s, evcc-Takt).
#[derive(Default)]
pub struct WallboxService {
    hub: Mutex<Option<Arc<WallboxHub>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl WallboxService {
    /// Der laufende Hub (nach `start`), z. B. für die Hauptwallbox im Geräte-Dienst.
    pub fn hub(&self) -> Option<Arc<WallboxHub>> {
        lock(&self.hub).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Victron-Wallbox eingestellt, aber mit dem Herstellerprofil nicht steuerbar (Node `victronWallboxBlocked`).
fn refresh_victron_warning(ctx: &Ctx) {
    let cfg = ctx.config.effective();
    let blocked = cfg.pointer("/wallbox/type").and_then(Value::as_str) == Some("victron")
        && victron_wallbox_blocked(&cfg, unsupported_profile_ids(&ctx.paths.profiles_dir).as_ref());
    if blocked {
        ctx.state.warn("wallbox_victron_blocked", crate::wallbox_victron_host::VICTRON_WALLBOX_BLOCKED_TEXT, false);
    } else {
        ctx.state.clear_warning("wallbox_victron_blocked");
    }
}

#[async_trait]
impl Service for WallboxService {
    fn name(&self) -> &'static str {
        "wallbox"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let io: Io = Arc::new(CtxIo::new(ctx.clone()));
        let hub = WallboxHub::new(&ctx, io);
        let mut inbox = ctx.bus.register(BUS_TARGET, 16)?;
        ctx.ports.wallbox.install(Arc::new(hub.port(&ctx)) as Arc<dyn dvhub_core::ports::WallboxPort>);
        // Treiber für die EOS-evcc-Brücke (`dvhub-ev`).
        let io2 = Arc::clone(&hub.io);
        ctx.ports.charger_adapters.install(Arc::new(crate::wallbox_bridge::HubChargerAdapters {
            cache: Arc::clone(&hub.cache),
            evcc: Arc::clone(&hub.evcc) as Arc<dyn EvccApi>,
            read_only: Arc::new(move || io2.read_only()),
        }) as Arc<dyn dvhub_core::ports::charger::ChargerAdapters>);
        let mut tasks = Vec::new();
        let h = Arc::clone(&hub);
        tasks.push(tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                // Je Befehl eine Aufgabe: ein Moduswechsel über die Brücke hält die Statusabfragen nicht auf.
                let h = Arc::clone(&h);
                tokio::spawn(async move {
                    let r = handle(&h, &env.cmd.name, &env.cmd.payload).await;
                    env.respond(r);
                });
            }
        }));
        let h = Arc::clone(&hub);
        tasks.push(tokio::spawn(every(
            ctx.shutdown.clone(),
            || 15_000,
            move || {
                let h = Arc::clone(&h);
                Box::pin(async move { h.ocpp.reconcile().await })
            },
        )));
        let h = Arc::clone(&hub);
        tasks.push(tokio::spawn(every(
            ctx.shutdown.clone(),
            || CHARGER_STATUS_INTERVAL_MS,
            move || {
                let h = Arc::clone(&h);
                Box::pin(async move {
                    h.charger_status.poll().await;
                })
            },
        )));
        let (h, h2) = (Arc::clone(&hub), Arc::clone(&hub));
        tasks.push(tokio::spawn(every(
            ctx.shutdown.clone(),
            move || h2.evcc.interval_ms().max(1000),
            move || {
                let h = Arc::clone(&h);
                Box::pin(async move { h.evcc.tick().await })
            },
        )));
        // Node `refreshVictronWallboxWarning`: Systemhinweis `wallbox_victron_blocked` beim Start und nach jeder Konfig-Änderung.
        let (c, mut rx, stop) = (ctx.clone(), ctx.config.subscribe(), ctx.shutdown.clone());
        tasks.push(tokio::spawn(async move {
            loop {
                refresh_victron_warning(&c);
                tokio::select! {
                    r = rx.changed() => if r.is_err() { return },
                    () = stop.wait() => return,
                }
            }
        }));
        *lock(&self.tasks) = tasks;
        *lock(&self.hub) = Some(hub);
        Ok(())
    }
    async fn stop(&self) {
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
        let h = lock(&self.hub).take();
        if let Some(h) = h {
            h.ocpp.stop().await;
        }
    }
}
