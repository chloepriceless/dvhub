//! Netzspannung am Victron-Netzzähler mit Unit-Suche: Modbus-Zweig von `services/grid-voltage.js` @ 84694cce
//! (`readModbus`): erst die gefundene bzw. eingestellte Unit (Vorgabe 100), bei falscher Unit (Modbus-Ausnahme oder
//! keine Spannung) die zuletzt verlorene, dann – höchstens alle 30 min – eine Suche über [`grid_scan_order`]
//! (typische Units 30–49 zuerst, Probe Register 2616). Takt (30 s, nicht bei Zählerfehlern) und Hintergrund-Lauf
//! hält der Poller.

use crate::plan::ReadBase;
use crate::poller::{GridVoltage, RegisterSource};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Instant;

pub const GRID_UNIT_RESCAN_MS: f64 = 30.0 * 60_000.0;
/// Probe des Netzzählers (`VICTRON_GRID_REGS.l1`).
pub const GRID_PROBE_ADDR: u16 = 2616;
const SOURCE: &str = "victron_modbus";

/// `GRID_SCAN_ORDER`: 30–49, dann die übrigen Units 1–247.
pub fn grid_scan_order() -> Vec<u8> {
    let typical: Vec<u8> = (30..50).collect();
    typical.iter().copied().chain((1..=247).filter(|u| !(30..50).contains(u))).collect()
}

/// Ein gefundener GX-Dienst.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub kind: String,
    pub unit_id: u8,
}

fn at_unit(base: &ReadBase, unit: u8) -> ReadBase {
    ReadBase { unit_id: unit, ..base.clone() }
}

/// `scanGxServices` (services/victron-gx/devices.js): je Unit die Proben (FC 3, 1 Register); Ausnahme = nicht hier,
/// drei stumme Antworten hintereinander = `gx_unreachable: …`. `base.unit_id` wird je Unit ersetzt.
pub async fn scan_gx_services<S: RegisterSource>(
    src: &S,
    base: &ReadBase,
    units: &[u8],
    probes: &[(&str, u16)],
    first_only: bool,
) -> Result<Vec<Found>, String> {
    let mut found = Vec::new();
    let mut silent = 0;
    for &unit in units {
        for (kind, address) in probes {
            let res = src
                .read(at_unit(base, unit).req(3, *address, 1))
                .await
                .and_then(|r| if r.is_empty() { Err(format!("short read {address}")) } else { Ok(r) });
            match res {
                Ok(_) => {
                    found.push(Found { kind: (*kind).into(), unit_id: unit });
                    if first_only {
                        return Ok(found);
                    }
                    silent = 0;
                }
                Err(e) if e.contains("exception") => silent = 0,
                Err(e) => {
                    silent += 1;
                    if silent >= 3 {
                        return Err(format!("gx_unreachable: {e}"));
                    }
                }
            }
        }
    }
    Ok(found)
}

/// Fehler einer Zähler-Lesung; `wrong_unit` = Modbus-Ausnahme oder keine Spannung (`NoGridVoltageError`).
#[derive(Debug, Clone)]
struct ReadErr {
    msg: String,
    wrong_unit: bool,
}

/// `readVictronGridVoltage` + Spannungsprüfung (`readAt`).
async fn read_at<S: RegisterSource>(src: &S, base: &ReadBase, unit: u8) -> Result<GridVoltage, ReadErr> {
    let b = at_unit(base, unit);
    let err = |m: String| ReadErr { wrong_unit: m.contains("modbus exception"), msg: m };
    let regs = src.read(b.req(3, GRID_PROBE_ADDR, 5)).await.map_err(err)?;
    let fr = src.read(b.req(3, 2644, 1)).await.map_err(err)?;
    if regs.len() < 5 {
        return Err(ReadErr { msg: "grid_meter_unreadable".into(), wrong_unit: false });
    }
    let volt = |r: Option<&u16>| r.filter(|x| **x != 0xffff).map(|x| f64::from(*x) / 10.0);
    let gv = GridVoltage {
        l1: volt(regs.first()),
        l2: volt(regs.get(2)),
        l3: volt(regs.get(4)),
        frequency_hz: fr.first().copied().filter(|x| *x != 0xffff).map(|x| f64::from(x) / 100.0),
        ..Default::default()
    };
    if gv.l1.is_none() && gv.l2.is_none() && gv.l3.is_none() {
        return Err(ReadErr { msg: "grid_meter_no_voltage".into(), wrong_unit: true });
    }
    Ok(gv)
}

/// Uhren für einen Lauf.
pub struct GvClocks<'a> {
    pub now_ms: &'a (dyn Fn() -> i64 + Send + Sync),
    pub mono_ms: &'a (dyn Fn() -> f64 + Send + Sync),
    pub mono_mark: &'a (dyn Fn() -> Instant + Send + Sync),
}

/// Zustand der Unit-Suche (`foundUnit`, `lostUnit`, `nextScanAt`).
#[derive(Debug, Clone, Default)]
pub struct VictronGridSearch {
    pub found_unit: Option<u8>,
    pub lost_unit: Option<u8>,
    next_scan_at: f64,
}

impl VictronGridSearch {
    fn ok(gv: GridVoltage, unit: u8, c: &GvClocks<'_>) -> GridVoltage {
        GridVoltage {
            updated_at: Some((c.now_ms)()),
            updated_mono: Some((c.mono_mark)()),
            source: Some(SOURCE.into()),
            unit_id: Some(unit),
            error: None,
            ..gv
        }
    }

    /// `setError(message)`: letzte Werte, Messzeit und Marke bleiben, Fehler ≤ 160 Zeichen.
    fn error(prev: Option<&GridVoltage>, msg: &str) -> GridVoltage {
        let p = prev.cloned().unwrap_or_default();
        GridVoltage { error: Some(msg.chars().take(160).collect()), source: Some(SOURCE.into()), unit_id: p.unit_id, ..p }
    }

    /// Ein Lauf (`readModbus`). `base.unit_id` ist die eingestellte Unit (Vorgabe 100). Ergebnis ist der neue
    /// `gridVoltage`-Stand; `log` bekommt `victron_grid_meter_{lost,found,not_found}`.
    pub async fn read_modbus<S: RegisterSource>(
        &mut self,
        src: &S,
        base: &ReadBase,
        prev: Option<&GridVoltage>,
        c: &GvClocks<'_>,
        log: &mut Vec<(String, Value)>,
    ) -> GridVoltage {
        let configured = base.unit_id;
        let unit = self.found_unit.unwrap_or(configured);
        match read_at(src, base, unit).await {
            Ok(m) => return Self::ok(m, unit, c),
            Err(e) if !e.wrong_unit => return Self::error(prev, &e.msg),
            Err(e) => {
                if let Some(f) = self.found_unit {
                    log.push((
                        "victron_grid_meter_lost".into(),
                        json!({ "unitId": f, "error": e.msg.chars().take(80).collect::<String>() }),
                    ));
                    self.lost_unit = Some(f);
                    self.found_unit = None;
                    self.next_scan_at = 0.0;
                }
            }
        }
        if let Some(lost) = self.lost_unit.filter(|l| *l != unit)
            && let Ok(m) = read_at(src, base, lost).await
        {
            self.found_unit = Some(lost);
            self.lost_unit = None;
            log.push(("victron_grid_meter_found".into(), json!({ "unitId": lost, "configuredUnitId": configured, "again": true })));
            return Self::ok(m, lost, c);
        }
        if (c.mono_ms)() < self.next_scan_at {
            return Self::error(prev, "grid_meter_not_found");
        }
        self.next_scan_at = (c.mono_ms)() + GRID_UNIT_RESCAN_MS;
        let mut units: Vec<u8> = grid_scan_order().into_iter().filter(|u| *u != unit).collect();
        while !units.is_empty() {
            let hit = match scan_gx_services(src, base, &units, &[("grid", GRID_PROBE_ADDR)], true).await {
                Ok(f) => f.first().map(|f| f.unit_id),
                Err(e) => return Self::error(prev, &e),
            };
            let Some(hit) = hit else { break };
            match read_at(src, base, hit).await {
                Ok(m) => {
                    self.found_unit = Some(hit);
                    self.lost_unit = None;
                    log.push(("victron_grid_meter_found".into(), json!({ "unitId": hit, "configuredUnitId": configured })));
                    return Self::ok(m, hit, c);
                }
                Err(e) if !e.wrong_unit => return Self::error(prev, &e.msg),
                Err(_) => {
                    let pos = units.iter().position(|u| *u == hit).map_or(0, |p| p + 1);
                    units = units.split_off(pos);
                }
            }
        }
        log.push(("victron_grid_meter_not_found".into(), json!({ "configuredUnitId": configured })));
        Self::error(prev, "grid_meter_not_found")
    }
}
