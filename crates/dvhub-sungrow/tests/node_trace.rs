//! Node-Tests als Spur-Vektoren (Node @84694cce, aufgezeichnet mit `tests/node-trace/run-all.sh`):
//! `sungrow-ems` (126), `sungrow-second` (104), „Master allein nach Frist“ (58), „Nur-Master/Slave-Altbefehl“ (43),
//! „externes Forced zurückgestellt“ (8), H-9 Modus 2 übernehmen (20). Jeder Unterschied zu Node ist ein Fehler, außer er
//! steht begründet in `docs/abweichungen/P07.md` und hier in [`ERLAUBT`].
//!
//! Neu aufzeichnen: `tests/node-trace/run-all.sh <node-worktree>/dvhub <ordner>`, dann `<ordner>/*.json.gz` nach
//! `tests/fixtures/node-trace/` kopieren. Einzelnen Test zeigen: `P07_TRACE_NUR=<teil des Testnamens>`.

mod trace;

use dvhub_sungrow::sungrow as sg;
use serde_json::{Value, json};
use trace::{Report, control_of, decision_of, load, replay_file};

/// JS `Number(x)` für Argumente (null/fehlend → None, Text → Zahl).
fn n(v: &Value) -> Option<f64> {
    match v {
        Value::Number(x) => x.as_f64(),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse().ok(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn numv(x: f64) -> Value {
    if x.is_finite() { json!(x) } else { Value::Null }
}
fn optv(x: Option<f64>) -> Value {
    x.map_or(Value::Null, numv)
}

/// Reine Funktionen dieses Crates mit den Node-Argumenten aufrufen; Ergebnis in Node-Form. `None` = kein Gegenstück in diesem Crate.
fn pure(name: &str, a: &Value) -> Option<Value> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    let o = arg(0);
    Some(match name {
        "decideEmsCommand" => {
            let d = sg::DecideIn {
                setpoint_w: n(&o["setpointW"]),
                grid_import_w: n(&o["gridImportW"]),
                battery_w: n(&o["batteryW"]),
                pv_w: n(&o["pvW"]),
                load_w: n(&o["loadW"]),
                max_charge_w: n(&o["maxChargeW"]),
                max_discharge_w: n(&o["maxDischargeW"]),
                band_w: n(&o["bandW"]).unwrap_or(300.0),
                gain: n(&o["gain"]).unwrap_or(0.7),
                min_power_w: n(&o["minPowerW"]).unwrap_or(50.0),
                no_grid_charge: o["noGridCharge"] == true,
                forced: o["forced"] == true,
                soc_pct: n(&o["socPct"]),
                floor_soc_pct: n(&o["floorSocPct"]),
                no_charge: o["noCharge"] == true,
                discharge_load_only: o["dischargeLoadOnly"] == true,
            };
            sg::decide_ems_command(&d).to_json()
        }
        "emsMatches" => {
            let dev = (!o.is_null()).then(|| sg::Dev {
                mode: n(&o["mode"]).unwrap_or(-1.0) as u16,
                cmd: n(&o["cmd"]).unwrap_or(-1.0) as u16,
                power_w: n(&o["powerW"]).unwrap_or(-1.0) as u16,
                at: 0,
            });
            let d = decision_of(&arg(1));
            json!(sg::ems_matches(
                dev.as_ref(),
                &d,
                n(&arg(2)).unwrap_or(0.0),
                n(&arg(3)).map_or(2, |x| x as u16),
                arg(4)["ignoreMode"] == true
            ))
        }
        "resolveSungrowControl" => {
            let c = sg::resolve_sungrow_control(&o);
            json!({ "mode": c.mode, "modeValue": c.mode_value, "heartbeatTimeoutS": c.heartbeat_timeout_s,
                    "heartbeatAfterMode": c.heartbeat_after_mode, "heartbeatWriteFc": c.heartbeat_write_fc,
                    "acceptDeviceHeartbeatS": c.accept_device_heartbeat_s, "keepaliveRegister": c.keepalive_register })
        }
        "sungrowSocFloorBufferPct" => numv(sg::sungrow_soc_floor_buffer_pct(&o)),
        "sungrowMasterAloneAfterMs" => numv(sg::sungrow_master_alone_after_ms(&o)),
        "sungrowDischargeFloorPct" => {
            numv(sg::sungrow_discharge_floor_pct(n(&o), n(&arg(1)), if a.get(2).is_some() { n(&arg(2)) } else { Some(0.0) }))
        }
        "sungrowChargeCeilPct" => numv(sg::sungrow_charge_ceil_pct(n(&o), n(&arg(1)))),
        "sungrowEffectivePowerW" => numv(sg::sungrow_effective_power_w(n(&o), n(&arg(1)), n(&arg(2)))),
        "resolveSungrowEmsOptions" => {
            let e = sg::resolve_sungrow_ems_options(if o.is_null() { None } else { Some(&o) });
            json!({ "bandW": e.band_w, "gain": e.gain, "minPowerW": e.min_power_w, "stepW": e.step_w, "regulateEveryMs": e.regulate_every_ms,
                    "telemetryMaxAgeMs": e.telemetry_max_age_ms, "targetMaxAgeMs": e.target_max_age_ms, "deviceRecheckMs": e.device_recheck_ms,
                    "maxPowerW": optv(e.max_power_w) })
        }
        "sungrowEmsConf" => sg::sungrow_ems_conf(&o).cloned().unwrap_or(Value::Null),
        "sungrowConfiguredRegulateMs" => numv(sg::sungrow_configured_regulate_ms(&o, arg(1)["isSlave"] == true)),
        "endpointKeyOf" => json!(sg::endpoint_key_of(&o)),
        "sungrowWrAtLimit" => json!(sg::sungrow_wr_at_limit(
            o["charge"] == true,
            n(&o["socPct"]),
            n(&o["floorPct"]),
            n(&o["ceilPct"]),
            n(&o["dischargeMarginPct"]).unwrap_or(0.0)
        )),
        "socBalanceWeights" => {
            let (m, s) = sg::soc_balance_weights(
                o["charge"] == true,
                n(&o["masterMax"]).unwrap_or(0.0),
                n(&o["slaveMax"]).unwrap_or(0.0),
                n(&o["masterSoc"]),
                n(&o["slaveSoc"]),
                n(&o["masterCapacityWh"]),
                n(&o["slaveCapacityWh"]),
                if o.get("marginPct").is_some() { n(&o["marginPct"]).unwrap_or(f64::NAN) } else { 5.0 },
            );
            json!({ "mW": numv(m), "sW": numv(s) })
        }
        "splitStrategyShares" => {
            let o = arg(1);
            // JS-Vorgaben gelten nur für fehlende Schlüssel (undefined), nicht für null.
            let dflt = |k: &str, d: Option<f64>| if o.get(k).is_some() { n(&o[k]) } else { d };
            let floor = dflt("floorSocPct", Some(0.0));
            let ceil = dflt("maxSocPct", Some(100.0));
            let s = sg::split_strategy_shares(
                arg(0).as_str().unwrap_or_default(),
                &sg::ShareArgs {
                    power_w: n(&o["powerW"]).unwrap_or(0.0),
                    charge: o["charge"] == true,
                    master_max: n(&o["masterMax"]).unwrap_or(0.0),
                    slave_max: n(&o["slaveMax"]).unwrap_or(0.0),
                    master_soc: n(&o["masterSoc"]),
                    slave_soc: n(&o["slaveSoc"]),
                    master_capacity_wh: n(&o["masterCapacityWh"]),
                    slave_capacity_wh: n(&o["slaveCapacityWh"]),
                    ratio_master_pct: dflt("ratioMasterPct", Some(50.0)).unwrap_or(f64::NAN),
                    min_power_w: dflt("minPowerW", Some(50.0)).unwrap_or(f64::NAN),
                    master_floor_pct: dflt("masterFloorPct", floor),
                    slave_floor_pct: dflt("slaveFloorPct", floor),
                    master_ceil_pct: dflt("masterCeilPct", ceil),
                    slave_ceil_pct: dflt("slaveCeilPct", ceil),
                    discharge_margin_pct: dflt("dischargeMarginPct", Some(0.0)).unwrap_or(f64::NAN),
                    master_stalled: o["masterStalled"] == true,
                    slave_stalled: o["slaveStalled"] == true,
                },
            );
            json!({ "masterW": numv(s.master_w), "slaveW": numv(s.slave_w), "slaveUncommanded": s.slave_uncommanded,
                    "masterOut": s.master_out, "slaveOut": s.slave_out })
        }
        "splitSungrowPower" => {
            let m = arg(1);
            let s = arg(2);
            let (mw, sw) = sg::split_sungrow_power(
                n(&o["powerW"]).unwrap_or(0.0),
                (n(&m["maxW"]).unwrap_or(0.0), n(&m["weight"]).unwrap_or(0.0)),
                (!s.is_null()).then(|| (n(&s["maxW"]).unwrap_or(0.0), n(&s["weight"]).unwrap_or(0.0))),
            );
            json!({ "masterW": numv(mw), "slaveW": numv(sw) })
        }
        "sungrowReserveWh" => {
            optv(sg::sungrow_reserve_wh(n(&o), n(&arg(1)).unwrap_or(0.0), if a.get(2).is_some() { n(&arg(2)).unwrap_or(0.0) } else { 0.0 }))
        }
        "sungrowHeadroomWh" => {
            optv(sg::sungrow_headroom_wh(n(&o), n(&arg(1)).unwrap_or(0.0), if a.get(2).is_some() { n(&arg(2)) } else { Some(100.0) }))
        }
        _ => return None,
    })
}

/// Erlaubte, begründete Unterschiede (Teiltext eines Befunds → Abweichung).
const ERLAUBT: &[(&str, &str)] = &[];

fn erlaubt(f: &str) -> bool {
    ERLAUBT.iter().any(|(t, _)| f.contains(t))
}

async fn check(file: &str, gz: &[u8]) -> Report {
    let trace = load(gz);
    let only = std::env::var("P07_TRACE_NUR").ok();
    let mut rep = replay_file(&trace, only.as_deref(), &pure).await;
    rep.found.retain(|f| !erlaubt(f));
    if let Ok(dir) = std::env::var("P07_TRACE_DUMP") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(format!("{dir}/{file}.txt"), rep.found.join("\n"));
    }
    eprintln!("{file}: {} Tests, {} Aufrufe, {} Funktionsaufrufe, {} Befunde", rep.tests, rep.calls, rep.fns, rep.found.len());
    for n in &rep.notes {
        eprintln!("  Hinweis: {n}");
    }
    rep
}

fn assert_clean(file: &str, rep: &Report) {
    let max: usize = std::env::var("P07_TRACE_MAX").ok().and_then(|x| x.parse().ok()).unwrap_or(40);
    assert!(
        rep.found.is_empty(),
        "{file}: {} Unterschiede zu Node:\n{}",
        rep.found.len(),
        rep.found.iter().take(max).cloned().collect::<Vec<_>>().join("\n")
    );
}

macro_rules! spur {
    ($fn:ident, $file:literal) => {
        #[tokio::test(flavor = "current_thread")]
        async fn $fn() {
            let rep = check($file, include_bytes!(concat!("fixtures/node-trace/", $file, ".json.gz"))).await;
            assert_clean($file, &rep);
        }
    };
}

spur!(spur_sungrow_ems, "sungrow-ems");
spur!(spur_sungrow_second, "sungrow-second");
spur!(spur_master_allein_nach_frist, "sungrow-master-allein-nach-frist");
spur!(spur_nur_master_slave_altbefehl, "sungrow-nur-master-slave-altbefehl");
spur!(spur_external_forced_zurueckgestellt, "sungrow-external-forced-zurueckgestellt");
spur!(spur_h9_modus2_uebernehmen, "sungrow-h9-modus2-uebernehmen");
spur!(spur_two_wr_default_forced, "sungrow-two-wr-default-forced");
spur!(spur_sg1_kein_waechter, "sungrow-sg1-kein-waechter");
spur!(spur_m37_m36, "sungrow-m37-m36");
spur!(spur_functions, "sungrow-functions");

#[test]
fn js_date_string_wie_node() {
    assert_eq!(trace::js_date_string(1_000_000), "Thu Jan 01 1970");
    assert_eq!(trace::js_date_string(1_796_688_000_000), "Tue Dec 08 2026");
    let _ = control_of(&json!({}));
}
