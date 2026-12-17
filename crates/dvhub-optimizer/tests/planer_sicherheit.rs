//! Sicherheitsregeln des internen Planers über viele Zufallsfälle: kein Netzladen ohne Freigabe, Leistungs-
//! und SoC-Grenzen, ohne Einspeise-Freigabe höchstens Eigenverbrauch, bei negativem Spot keine Einspeisung.

#![allow(clippy::unwrap_used)]

use dvhub_optimizer::battery_model::{SimParams, SimStep, simulate_soc};
use dvhub_optimizer::confidence_gate::Gate;
use dvhub_optimizer::forecast_normalizer::Slot;
use dvhub_optimizer::heuristic_optimizer::{BatteryModel, PlanInput, build_heuristic_schedule, plan_to_json};
use dvhub_optimizer::internal_planner::{MispelState, PlanEnv, internal_grid_slots, plan_internal, schedule_json};
use dvhub_optimizer::milp_battery_optimizer::build_model;
use serde_json::{Value, json};

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn pick<T: Copy>(&mut self, a: &[T]) -> T {
        a[(self.f() * a.len() as f64) as usize % a.len()]
    }
}

const T0: f64 = 1_796_860_800_000.0; // 2026-12-09T00:00:00Z

struct Case {
    prices: Vec<Slot>,
    pv: Vec<Slot>,
    load: Vec<Slot>,
    battery: BatteryModel,
    gate: Gate,
    charge: bool,
    discharge: bool,
}

fn case(r: &mut Rng) -> Case {
    let n = r.pick(&[8usize, 24, 96, 192]);
    let neg = r.f() < 0.5;
    let (mut prices, mut pv, mut load) = (Vec::new(), Vec::new(), Vec::new());
    let pv_peak = r.pick(&[0.0, 5000.0, 15000.0]);
    for i in 0..n {
        let ts = T0 + i as f64 * 900_000.0;
        let h = (i as f64 / 4.0) % 24.0;
        let spot = if neg && (10.0..15.0).contains(&h) { -5.0 - r.f() * 60.0 } else { (r.f() - 0.2) * 40.0 };
        let import = if r.f() < 0.3 { spot } else { 25.0 + spot * 1.19 };
        let feed = if spot < 0.0 { 0.0 } else { r.pick(&[7.78, spot, 0.0]) };
        prices.push(Slot {
            ts,
            end_ts: ts + 900_000.0,
            confidence: Some(0.4 + r.f() * 0.6),
            ct_kwh: Some(spot),
            import_ct_kwh: Some(import),
            feed_in_ct_kwh: Some(feed),
            ..Slot::default()
        });
        let sun = ((h - 6.0) / 12.0 * std::f64::consts::PI).sin().max(0.0);
        pv.push(Slot {
            ts,
            end_ts: ts + 900_000.0,
            power_w: Some((pv_peak * sun * r.f()).round()),
            confidence: Some(0.8),
            ..Slot::default()
        });
        load.push(Slot {
            ts,
            end_ts: ts + 900_000.0,
            power_w: Some((200.0 + r.f() * 4000.0).round()),
            confidence: Some(0.8),
            ..Slot::default()
        });
    }
    let cap = r.pick(&[5000.0, 10000.0, 77000.0]);
    let max_c = r.pick(&[3000.0, 11000.0, 24000.0]);
    let max_d = r.pick(&[3000.0, 8000.0, 24000.0]);
    let min_soc = r.pick(&[5.0, 10.0, 30.0]);
    Case {
        prices,
        pv,
        load,
        battery: BatteryModel {
            capacity_wh: cap,
            max_soc_pct: r.pick(&[100.0, 90.0]),
            max_charge_w: max_c,
            max_discharge_w: max_d,
            current_soc_pct: min_soc + r.f() * (90.0 - min_soc),
        },
        gate: Gate {
            min_soc_pct: min_soc,
            max_discharge_w: max_d * r.pick(&[0.6, 1.0]),
            allow_sell: r.f() < 0.7,
            charge_window_multiplier: r.pick(&[0.7, 1.0]),
        },
        charge: r.f() < 0.5,
        discharge: r.f() < 0.5,
    }
}

fn at(slots: &[Slot], ts: f64) -> f64 {
    slots.iter().find(|s| s.covers(ts)).map_or(0.0, Slot::power)
}

#[test]
fn milp_haelt_freigaben_grenzen_und_negativpreis() {
    let mut r = Rng(0x09b0_5eed);
    let (mut solved, mut neg_slots, mut burn) = (0, 0, 0);
    for k in 0..150 {
        let c = case(&mut r);
        let input = PlanInput {
            price_slots: &c.prices,
            pv_slots: &c.pv,
            load_slots: &c.load,
            battery: c.battery,
            gate: c.gate,
            allow_grid_charge: c.charge,
            allow_grid_discharge: c.discharge,
        };
        let model = build_model(&input).unwrap();
        let Some(v) = model.solve() else { continue };
        solved += 1;
        let eps = 1e-3;
        for (t, x) in v.iter().enumerate() {
            let [charge, discharge, self_w, export_w, soc] = *x;
            let s = &c.prices[t];
            let (pv, load) = (at(&c.pv, s.ts), at(&c.load, s.ts));
            // Grenzen
            assert!(charge <= c.battery.max_charge_w + eps && charge >= -eps, "Fall {k} t{t}: Laden {charge}");
            assert!(discharge <= c.gate.max_discharge_w + eps && discharge >= -eps, "Fall {k} t{t}: Entladen {discharge}");
            let (lo, hi) = (c.gate.min_soc_pct / 100.0 * c.battery.capacity_wh, c.battery.max_soc_pct / 100.0 * c.battery.capacity_wh);
            assert!(soc >= lo - eps && soc <= hi + eps, "Fall {k} t{t}: SoC {soc} außerhalb [{lo}, {hi}]");
            assert!((self_w + export_w - discharge).abs() < eps && self_w <= load.max(0.0).round() + eps);
            // Fester Gleichstand-Bruch (P09b-1): nie zugleich laden und entladen – außer wo das Node-Ziel es wirklich
            // belohnt: negativer Bezugspreis (Energie über die Verluste „verbrennen“, Befund F-P09b-1) oder Bezug
            // billiger als Einspeisung (Durchleiten).
            let (imp, feed) = (s.import_ct_kwh.unwrap(), s.feed_in_ct_kwh.unwrap());
            if imp >= 0.0 && imp >= feed {
                assert!(!(charge > 1.0 && discharge > 1.0), "Fall {k} t{t}: lädt {charge} W und entlädt {discharge} W zugleich");
            } else if charge > 1.0 && discharge > 1.0 {
                burn += 1;
                // F-P09b-1: gemeldet wird die Netto-Leistung, nie „entladen“, wenn das LP netto lädt.
                let plan = dvhub_optimizer::milp_battery_optimizer::schedule_from(&input, &v);
                let got = plan.iter().find(|p| p.ts == s.ts).map_or(0.0, |p| p.power_w);
                let net = (charge - discharge).round();
                assert!(
                    (got - net).abs() <= 1.0 || (net.abs() < 1.0 && got == 0.0),
                    "Fall {k} t{t}: lädt {charge} W, entlädt {discharge} W zugleich – gemeldet {got} W statt netto {net} W"
                );
                if let Some(p) = plan.iter().find(|p| p.ts == s.ts) {
                    let d = p.discharge_self_w.unwrap_or(0.0) + p.discharge_export_w.unwrap_or(0.0);
                    assert!(d <= (-net).max(0.0) + 2.0, "Fall {k} t{t}: Entlade-Anteile {d} W bei netto {net} W");
                }
            }
            // Kein Netzladen ohne Freigabe: höchstens PV-Überschuss.
            if !c.charge {
                assert!(
                    charge <= (pv - load).max(0.0).round() + eps,
                    "Fall {k} t{t}: Netzladen ohne Freigabe ({charge} W, PV {pv}, Last {load})"
                );
            }
            // Ohne Einspeise-Freigabe höchstens die Last.
            if !c.discharge {
                assert!(discharge <= load.max(0.0).round() + eps, "Fall {k} t{t}: Einspeisung ohne Freigabe");
            }
            // Negativer Spot: keine Akku-Einspeisung.
            if s.ct_kwh.unwrap() < 0.0 {
                neg_slots += 1;
                assert!(export_w <= eps, "Fall {k} t{t}: Einspeisung {export_w} W bei negativem Spot {}", s.ct_kwh.unwrap());
            }
        }
    }
    eprintln!("MILP: {solved} Fälle, {neg_slots} Negativ-Slots, {burn} Slots laden+entladen bei negativem Bezugspreis");
    assert!(solved > 50 && neg_slots > 100, "zu wenig geprüft: {solved} Fälle, {neg_slots} Negativ-Slots");
}

#[test]
fn regelplaner_haelt_freigaben_und_negativpreis() {
    let mut r = Rng(0x09b0_0001);
    let mut checked = 0;
    for k in 0..300 {
        let c = case(&mut r);
        let input = PlanInput {
            price_slots: &c.prices,
            pv_slots: &c.pv,
            load_slots: &c.load,
            battery: c.battery,
            gate: c.gate,
            allow_grid_charge: c.charge,
            allow_grid_discharge: c.discharge,
        };
        let plan = build_heuristic_schedule(&input);
        let sim = simulate_soc(&SimParams {
            initial_soc_pct: c.battery.current_soc_pct,
            capacity_wh: c.battery.capacity_wh,
            max_charge_w: c.battery.max_charge_w,
            max_discharge_w: c.battery.max_discharge_w,
            min_soc_pct: c.gate.min_soc_pct,
            max_soc_pct: c.battery.max_soc_pct,
            schedule: plan.iter().map(|s| SimStep { ts: s.ts, power_w: s.power_w, dt_hours: 0.25 }).collect(),
            ..SimParams::default()
        });
        for (s, p) in plan.iter().zip(&sim) {
            checked += 1;
            if !c.charge {
                assert!(s.power_w < 0.0, "Fall {k}: Netzladen ohne Freigabe {s:?}");
            }
            assert!(s.power_w <= c.battery.max_charge_w && -s.power_w <= c.gate.max_discharge_w + 0.5, "Fall {k}: Grenze {s:?}");
            assert!(p.soc_pct >= c.gate.min_soc_pct - 0.1 && p.soc_pct <= c.battery.max_soc_pct + 0.1, "Fall {k}: SoC {p:?}");
            let spot = c.prices.iter().find(|x| x.ts == s.ts).unwrap().ct_kwh.unwrap();
            let load = at(&c.load, s.ts);
            if s.power_w < 0.0 && (spot < 0.0 || !(c.discharge && c.gate.allow_sell)) {
                assert!(-s.power_w <= load + 0.5, "Fall {k}: Einspeisung {s:?} (Spot {spot}, Last {load})");
            }
        }
    }
    assert!(checked > 500, "zu wenig geprüft: {checked}");
}

/// Ganzlauf: aus dem internen Plan entstehen bei negativem Spot keine Einspeise-Sollwerte (P09b-4), und ohne
/// Netzlade-Freigabe keine Lade-Sollwerte über die Last hinaus.
#[test]
fn ganzlauf_keine_einspeise_sollwerte_bei_negativem_preis() {
    let mut r = Rng(0x09b0_0002);
    let mispel = MispelState::default();
    let ident = |x: f64| x;
    let (mut neg_checked, mut neg_raw) = (0, 0);
    for k in 0..40 {
        let c = case(&mut r);
        let iso = |ms: f64| dvhub_optimizer::jsv::iso(ms as i64);
        let sec = |s: &[Slot], key: &str| -> Value {
            json!({"resolution": "15min", "slots": s.iter().map(|x| {
                let v = if key == "ctKwh" { x.ct_kwh } else { x.power_w };
                json!({"start": iso(x.ts), "end": iso(x.end_ts), key: v, "confidence": x.confidence})
            }).collect::<Vec<_>>()})
        };
        let fc = json!({"price": sec(&c.prices, "ctKwh"), "pv": sec(&c.pv, "powerW"), "load": sec(&c.load, "powerW")});
        let cfg = json!({"optimizer": {
            "allowGridCharge": c.charge, "allowGridDischarge": c.discharge, "gridChargeWithoutMispel": true,
            "batteryCapacityWh": c.battery.capacity_wh, "maxChargeW": c.battery.max_charge_w,
            "maxDischargeW": c.battery.max_discharge_w, "minSocPct": c.gate.min_soc_pct,
            "strategy": if k % 3 == 0 { "heuristic" } else { "auto" },
        }, "userEnergyPricing": {"mode": "fixed", "fixedGrossImportCtKwh": 30}});
        let price = |_ts: f64, _ct: Option<f64>, _p: &Value, _tz: &str| Some(30.0);
        let env = PlanEnv {
            plan_cfg: &cfg,
            planning_min_soc_pct: &ident,
            soc_pct: Some(c.battery.current_soc_pct),
            grid_share_locked: false,
            import_price: &price,
            mispel: &mispel,
            now_ms: T0,
        };
        let plan = plan_internal(&cfg, &fc, &env).unwrap();
        let slots = internal_grid_slots(&plan, &schedule_json(&plan), T0);
        // Ohne Schutz (reine Leistungsbilanz wie Node) – zählt, wie oft der Schutz hier greifen muss.
        let pv = dvhub_optimizer::forecast_normalizer::slots_to_json(&plan.normalized.pv.slots);
        let ld = dvhub_optimizer::forecast_normalizer::slots_to_json(&plan.normalized.load.slots);
        let raw =
            dvhub_optimizer::schedule_builder::optimizer_slots_to_grid_setpoints(Some(&schedule_json(&plan)), Some(&pv), Some(&ld), 300.0);
        neg_raw += raw.iter().filter(|s| dvhub_optimizer::internal_planner::negative_price_export(s, &c.prices)).count();
        for s in &slots {
            let ts = s["ts"].as_f64().unwrap();
            let spot = c.prices.iter().find(|x| x.covers(ts)).unwrap().ct_kwh.unwrap();
            let w = s["powerW"].as_f64().unwrap();
            if spot < 0.0 {
                neg_checked += 1;
                assert!(w >= 0.0, "Fall {k}: Einspeise-Sollwert {w} W bei Spot {spot} ({s})");
            }
            if !c.charge {
                // Ladesollwert (Netzbezug) darf nur aus der Last kommen, nicht aus Netzladen.
                let load = at(&c.load, ts);
                assert!(
                    w <= load.round() + 1.0,
                    "Fall {k}: Netzbezug {w} W über Last {load} ohne Freigabe ({})",
                    plan_to_json(&plan.schedule)
                );
            }
        }
    }
    assert!(neg_raw > 5, "Schutz nie gefordert: {neg_raw} Einspeise-Sollwerte bei negativem Spot ohne Schutz ({neg_checked} geprüft)");
}

/// Mehrtages-Grenze D-31 (30 % der Kapazität), Werte aus Node 84694cce (`assessMultiDayHold`, 10 kWh, morgen
/// 3,5 bzw. 2,9 kWh PV bei 9 kWh Last, Einspeisung 7,78 ct, Bezug 30 ct, η 0,92).
#[test]
fn mehrtages_grenze_wie_node() {
    use dvhub_optimizer::multi_day::assess_multi_day_hold;
    let now = 1_796_904_000_000.0; // 2026-12-09T12:00Z
    let tm = 1_796_943_600_000.0; // 2026-12-09T23:00Z = Mitternacht Berlin
    let s = |w: f64| Slot { ts: tm + 36_000_000.0, end_ts: tm + 39_600_000.0, power_w: Some(w), confidence: Some(0.9), ..Slot::default() };
    let a = assess_multi_day_hold(&[s(3500.0)], &[s(9000.0)], 10000.0, 7.78, 30.0, 0.92, "Europe/Berlin", now);
    assert_eq!(a.to_json(), json!({"holdBattery": false, "reason": "tomorrow_has_pv", "tomorrowPvKwh": 3.5, "tomorrowDeficitKwh": 0}));
    let b = assess_multi_day_hold(&[s(2900.0)], &[s(9000.0)], 10000.0, 7.78, 30.0, 0.92, "Europe/Berlin", now);
    assert_eq!(b.reason, "tomorrow_low_pv_hold");
    assert!(b.hold_battery && (b.tomorrow_deficit_kwh - 6.1).abs() < 1e-9);
}

/// Fester Gleichstand-Bruch (P09b-1): bei gleichem Bezugs- und Einspeisepreis (Eigenverbrauch und Einspeisung gleich
/// viel wert) erst Eigenverbrauch, und bei flachem Preis mit PV-Überschuss nie zugleich laden und entladen.
#[test]
fn gleichstand_fest_gebrochen() {
    let mut r = Rng(0x09b0_0003);
    let mut checked = 0;
    for k in 0..30 {
        let n = 48;
        let price = 20.0;
        let mut c = case(&mut r);
        c.prices = (0..n)
            .map(|i| {
                let ts = T0 + i as f64 * 900_000.0;
                Slot {
                    ts,
                    end_ts: ts + 900_000.0,
                    confidence: Some(0.9),
                    ct_kwh: Some(price),
                    import_ct_kwh: Some(price),
                    feed_in_ct_kwh: Some(price),
                    ..Slot::default()
                }
            })
            .collect();
        c.pv.truncate(n);
        c.load.truncate(n);
        let input = PlanInput {
            price_slots: &c.prices,
            pv_slots: &c.pv,
            load_slots: &c.load,
            battery: c.battery,
            gate: c.gate,
            allow_grid_charge: c.charge,
            allow_grid_discharge: true,
        };
        let Some(v) = build_model(&input).unwrap().solve() else { continue };
        for (t, x) in v.iter().enumerate() {
            let [charge, discharge, self_w, export_w, _] = *x;
            let load = at(&c.load, c.prices[t].ts).max(0.0).round();
            assert!(!(charge > 1.0 && discharge > 1.0), "Fall {k} t{t}: lädt {charge} und entlädt {discharge}");
            if export_w > 1.0 {
                assert!(self_w >= load - 1.0, "Fall {k} t{t}: speist {export_w} W ein, Eigenverbrauch {self_w} < Last {load}");
            }
            checked += usize::from(discharge > 1.0);
        }
    }
    assert!(checked > 20, "zu wenig Entlade-Slots geprüft: {checked}");
}

/// S13-Planer P1 „Heuristik kehrt Entladen um“: Akku bei 19 % unter der Untergrenze 20 %, teurer Slot mit geplantem
/// Entladen. Der Plan darf daraus kein Laden machen (Node: `+384 W`). Vorher rot.
#[test]
fn heuristik_macht_aus_entladen_unter_der_untergrenze_kein_laden() {
    use dvhub_optimizer::confidence_gate::Gate;
    use dvhub_optimizer::forecast_normalizer::Slot;
    use dvhub_optimizer::heuristic_optimizer::{BatteryModel, PlanInput, build_heuristic_schedule};
    let h = 3_600_000.0;
    let slot = |i: f64, ct: f64| Slot {
        ts: i * h,
        end_ts: (i + 1.0) * h,
        confidence: None,
        ct_kwh: Some(ct),
        power_w: None,
        import_ct_kwh: Some(ct),
        feed_in_ct_kwh: Some(ct),
    };
    let prices = [slot(0.0, 10.0), slot(1.0, 20.0), slot(2.0, 20.0), slot(3.0, 90.0)];
    let load = [slot(3.0, 0.0)].map(|mut s| {
        s.power_w = Some(500.0);
        s
    });
    let input = PlanInput {
        price_slots: &prices,
        pv_slots: &[],
        load_slots: &load,
        battery: BatteryModel {
            capacity_wh: 10_000.0,
            max_soc_pct: 100.0,
            max_charge_w: 5000.0,
            max_discharge_w: 5000.0,
            current_soc_pct: 19.0,
        },
        gate: Gate { min_soc_pct: 20.0, max_discharge_w: 5000.0, allow_sell: false, charge_window_multiplier: 1.0 },
        allow_grid_charge: false,
        allow_grid_discharge: false,
    };
    for sl in build_heuristic_schedule(&input) {
        assert!(sl.power_w <= 0.0, "kein Laden aus einem Entlade-Slot: {sl:?}");
    }
}
