//! Weiche Reserve (A-P09-46) im Tageslauf über den ganzen DVhub-Weg: Einstellung → Abgleich → Planer → Lösung → Adapter →
//! Regelwerte. Aufbau wie die Nachstell-Skripte zu Akkudoktor-EOS #1689: 29,4 kWh, 1 kW Last, Reserve 50 %, kein PV.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, RunOutcome, run_ohm};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Value, json};
use std::sync::Arc;

const DAY0: i64 = 1_796_770_800_000; // 09.12.2026 00:00 Berlin
const HOUR: i64 = 3_600_000;

type Tariff = fn(f64) -> f64;

fn between(h: f64, from: f64, to: f64) -> bool {
    (from..to).contains(&h)
}
/// Octopus Heat [ct].
fn heat(h: f64) -> f64 {
    if between(h, 2.0, 6.0) || between(h, 12.0, 16.0) {
        25.91
    } else if between(h, 18.0, 21.0) {
        37.91
    } else {
        32.92
    }
}
/// A: Heat und Modul 3 von Netze BW.
fn heat_netze_bw(h: f64) -> f64 {
    heat(h) - if between(h, 10.0, 14.0) { 5.12 } else { 0.0 } + if between(h, 17.0, 22.0) { 3.93 } else { 0.0 }
}
fn go(h: f64) -> f64 {
    33.0 - if between(h, 0.0, 5.0) { 8.0 } else { 0.0 }
}
/// B: Go und Modul 3 von LVN.
fn go_lvn(h: f64) -> f64 {
    go(h) - if between(h, 10.0, 15.0) { 4.67 } else { 0.0 } + if between(h, 17.0, 21.0) { 2.82 } else { 0.0 }
}
/// C: Go und Modul 3 von swa Netze (Quartal 1 und 4).
fn go_swa(h: f64) -> f64 {
    go(h) - if between(h, 1.5, 5.0) { 4.83 } else { 0.0 } + if between(h, 17.0, 19.0) { 4.56 } else { 0.0 }
}
/// D: fester Preis.
fn flat(_: f64) -> f64 {
    33.0
}
/// Unterschied, der die Verluste nicht deckt.
fn nearly_flat(h: f64) -> f64 {
    if between(h, 0.0, 6.0) { 30.0 } else { 30.5 }
}
/// Nur 28 ct (12–14 Uhr) decken gegen 31,5 ct die Verluste, 30 ct nicht.
fn small_steps(h: f64) -> f64 {
    if between(h, 12.0, 14.0) {
        28.0
    } else if between(h, 18.0, 21.0) {
        31.5
    } else {
        30.0
    }
}
/// Tageslauf aus dem Kommentar zu #1689.
fn three_levels(h: f64) -> f64 {
    if between(h, 0.0, 5.0) {
        10.0
    } else if between(h, 11.0, 15.0) {
        13.0
    } else {
        30.0
    }
}
/// Trockner-Fall: nur nachts günstig.
fn night(h: f64) -> f64 {
    if between(h, 0.0, 5.0) { 16.5 } else { 26.5 }
}

fn config(interval_s: i64, reserve: Value) -> Value {
    let mut c = json!({
        "updateChannel": "dev",
        "timeZone": "Europe/Berlin",
        "manufacturer": "victron",
        "optimizer": {
            "eosProxy": {"enabled": true}, "primarySource": "eos",
            "batteryCapacityWh": 29400, "maxChargeW": 6000, "maxDischargeW": 6000, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 10, "maxSocPct": 100, "allowGridCharge": true, "mispel": {"mode": "pauschal"},
            "eosOptimizationIntervalSec": interval_s, "inverterMaxPowerW": 10000, "ruleHorizonHours": 24,
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 0}},
    });
    for (k, v) in reserve.as_object().unwrap() {
        c["optimizer"][k] = v.clone();
    }
    c
}

fn soft(from: &str) -> Value {
    json!({"eosReserveSocPct": 50, "eosReserveWindows": [{"start": from, "end": "00:00"}]})
}

fn forecasts(tariff: Tariff, load_w: f64) -> ForecastInput {
    let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
    for quarter in -96..5 * 96 {
        let t = DAY0 + quarter * HOUR / 4;
        let h = (quarter as f64 / 4.0).rem_euclid(24.0);
        f.pv_w.push((t, 0.0));
        f.load_w.push((t, load_w));
        f.price_eur_per_wh.push((t, tariff(h) / 100_000.0));
        f.feed_in_eur_per_wh.push((t, 7.0 / 100_000.0));
    }
    f
}

struct Plant {
    clock: Arc<FakeClock>,
    svc: Arc<OptimizerService>,
    state: EosRunState,
    forecasts: ForecastInput,
    interval_ms: i64,
}

impl Plant {
    async fn start(tariff: Tariff, interval_s: i64, reserve: Value) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("dvhub-weich-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config = config(interval_s, reserve);
        let clock = FakeClock::new(DAY0);
        let clock = Arc::new(clock);
        let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
        let svc = Arc::new(OptimizerService::new());
        Arc::new(OptimizerHandle(svc.clone())).start(ctx).await.unwrap();
        Plant { clock, svc, state: EosRunState::default(), forecasts: forecasts(tariff, 1000.0), interval_ms: interval_s * 1000 }
    }

    /// Ein Lauf zum Zeitpunkt; liefert auch die Zeilen der Lösung.
    fn plan(&mut self, now: i64, soc: f64) -> (RunOutcome, Vec<Value>) {
        self.clock.set(now);
        let sync = self.svc.config_sync.lock().unwrap().clone().unwrap();
        let out = run_ohm(&sync, &self.forecasts, soc, &mut self.state).unwrap();
        let engine = self.svc.engine.lock().unwrap().clone().unwrap();
        let sol = engine.handle("GET", "/v1/energy-management/optimization/solution", None, now).body.unwrap();
        (out, sol["solution"]["data"].as_object().unwrap().values().cloned().collect())
    }
}

/// Ergebnis eines Tageslaufs, der den Plänen folgt.
struct Day {
    /// Ladestand an jeder Slotgrenze: (Stunde, %).
    soc: Vec<(f64, f64)>,
    /// Slots mit Netzladen: (Stunde, ct/kWh).
    charged: Vec<(f64, f64)>,
    slot_h: f64,
}

impl Day {
    fn lowest(&self, from: f64, to: f64) -> f64 {
        self.soc.iter().filter(|(h, _)| (from..=to).contains(h)).map(|(_, s)| *s).fold(f64::INFINITY, f64::min)
    }
    fn at(&self, h: f64) -> f64 {
        self.soc.iter().find(|(x, _)| (x - h).abs() < 1e-6).unwrap().1
    }
    /// Aus dem Netz geladene Energie zwischen zwei Stunden, Anstieg des Ladestands [%].
    fn charged_pct(&self, from: f64, to: f64) -> f64 {
        self.charged.iter().filter(|(h, _)| (from..to).contains(h)).map(|(h, _)| self.at(h + self.slot_h) - self.at(*h)).sum()
    }
    /// Geladene Prozentpunkte zu einem Preis über `ct`.
    fn charged_above(&self, ct: f64) -> f64 {
        self.charged.iter().filter(|(_, price)| *price > ct + 1e-9).map(|(h, _)| self.at(h + self.slot_h) - self.at(*h)).sum()
    }
    fn dearest_charge(&self) -> f64 {
        self.charged.iter().map(|(_, ct)| *ct).fold(0.0, f64::max)
    }
    fn charge_times(&self) -> String {
        let mut out: Vec<(f64, f64)> = Vec::new();
        for (h, _) in &self.charged {
            match out.last_mut() {
                Some((_, end)) if (*end - h).abs() < 1e-6 => *end = h + self.slot_h,
                _ => out.push((*h, h + self.slot_h)),
            }
        }
        out.iter().map(|(a, b)| format!("{a}-{b}")).collect::<Vec<_>>().join(" ")
    }
    fn line(&self, name: &str) {
        println!(
            "{name:<42} Tiefststand 5-24 {:5.1} %, 24 Uhr {:5.1} %, 30 Uhr {:5.1} %, laden {} (höchstens {:.2} ct)",
            self.lowest(6.0, 24.0),
            self.at(24.0),
            self.at(30.0),
            self.charge_times(),
            self.dearest_charge()
        );
    }
}

/// 30 Stunden im Takt des Rasters; jeder Lauf beginnt beim Ladestand, den der letzte Plan erreicht hat. `dryer`: zu dieser
/// Stunde sind 12 Prozentpunkte ungeplant verbraucht.
async fn day(tariff: Tariff, interval_s: i64, reserve: Value, start: f64, dryer: Option<f64>) -> Day {
    let mut plant = Plant::start(tariff, interval_s, reserve).await;
    let slot_h = interval_s as f64 / 3600.0;
    let (mut soc, mut out) = (start, Day { soc: vec![(0.0, start)], charged: Vec::new(), slot_h });
    for i in 0..(30.0 / slot_h) as i64 {
        let (_, rows) = plant.plan(DAY0 + i * plant.interval_ms, soc);
        let h = i as f64 * slot_h;
        if rows[0]["genetic_ac_charge_factor"].as_f64().unwrap() > 0.0 {
            out.charged.push((h, tariff(h % 24.0)));
        }
        soc = rows[1]["battery1_soc_factor"].as_f64().unwrap() * 100.0;
        if dryer.is_some_and(|d| (d - h - slot_h).abs() < 1e-6) {
            soc -= 12.0;
        }
        out.soc.push((h + slot_h, soc));
    }
    out
}

/// Nachgestellter Betrieb: Der Regeltakt führt nur die Regeln aus, sonst deckt der Akku die Last und nimmt PV-Überschuss auf.
struct Operation {
    tariff: Tariff,
    interval_s: i64,
    reserve: Value,
    dryer: Option<f64>,
    /// Wirkliche Last gegenüber der Prognose (1 kW).
    load_factor: f64,
    /// Spitze eines PV-Tags 9–15 Uhr [W], wie vorhergesagt.
    pv_peak_w: f64,
}

struct Operated {
    soc: Vec<(f64, f64)>,
    /// Gekauft von 6 bis 30 Uhr: ct/kWh → kWh.
    bought: std::collections::BTreeMap<i64, f64>,
    /// Netzladung 6 bis 30 Uhr: (Stunde, kWh ab Netz).
    charged: Vec<(f64, f64)>,
    /// Einspeisung aus dem Akku [kWh].
    battery_export: f64,
    /// Stunden mit Halteregel.
    held: Vec<f64>,
}

impl Operated {
    fn at(&self, h: f64) -> f64 {
        self.soc.iter().find(|(x, _)| (x - h).abs() < 1e-6).unwrap().1
    }
    fn lowest(&self, from: f64, to: f64) -> f64 {
        self.soc.iter().filter(|(h, _)| (from..=to).contains(h)).map(|(_, s)| *s).fold(f64::INFINITY, f64::min)
    }
    fn charged_kwh(&self) -> f64 {
        self.charged.iter().map(|(_, kwh)| kwh).sum()
    }
    fn line(&self, name: &str) {
        let bought: Vec<String> = self.bought.iter().map(|(ct, kwh)| format!("{:.2} ct: {kwh:.1}", *ct as f64 / 100.0)).collect();
        println!(
            "{name:<34} tiefst {:5.1} %, 6 Uhr {:5.1} %, 30 Uhr {:5.1} % | Kauf 6-30 Uhr [kWh] {} | Netzladung {:.1} | Akku-Einspeisung {:.2}",
            self.lowest(6.0, 24.0),
            self.at(6.0),
            self.at(30.0),
            bought.join(", "),
            self.charged_kwh(),
            self.battery_export
        );
    }
}

impl Operation {
    fn new(tariff: Tariff, interval_s: i64, reserve: Value) -> Self {
        Self { tariff, interval_s, reserve, dryer: None, load_factor: 1.0, pv_peak_w: 0.0 }
    }

    async fn run(&self) -> Operated {
        // Wirkungsgrad je Richtung aus `roundTripEfficiency` 0,9.
        let eta = 0.9_f64.sqrt();
        let pv_at = |h: f64| {
            self.pv_peak_w * (((h % 24.0) - 9.0) / 6.0 * std::f64::consts::PI).sin().max(0.0) * f64::from(between(h % 24.0, 9.0, 15.0))
        };
        let mut plant = Plant::start(self.tariff, self.interval_s, self.reserve.clone()).await;
        for (t, w) in &mut plant.forecasts.pv_w {
            *w = pv_at(((*t - DAY0) as f64 / HOUR as f64).rem_euclid(24.0));
        }
        let slot_h = self.interval_s as f64 / 3600.0;
        let mut soc = 50.0;
        let mut out =
            Operated { soc: vec![(0.0, soc)], bought: Default::default(), charged: Vec::new(), battery_export: 0.0, held: Vec::new() };
        for i in 0..(30.0 / slot_h) as i64 {
            let now = DAY0 + i * plant.interval_ms;
            let h = i as f64 * slot_h;
            let (result, _) = plant.plan(now, soc);
            let rule = result.slots.iter().find(|r| r["ts"].as_i64() == Some(now)).cloned().unwrap_or(Value::Null);
            let watts = |key: &str| rule[key].as_f64().unwrap_or(0.0);
            // Viertelstunden, damit PV und Last im Stundenraster nicht gemittelt werden.
            for q in 0..(slot_h * 4.0) as i64 {
                let t = h + q as f64 / 4.0;
                let mut load = 1000.0 * self.load_factor;
                // Trockner: 12 Prozentpunkte in der Stunde vor `dryer`.
                if self.dryer.is_some_and(|d| between(t, d - 1.0, d)) {
                    load += 0.12 * 29_400.0 * eta;
                }
                let net = load - pv_at(t);
                let target = match rule["planAction"].as_str() {
                    None => 0.0,
                    Some("eos_reserve_hold") => watts("powerW").min((net - 50.0).max(0.0)),
                    Some("eos_grid_charge") => watts("powerW"),
                    Some("eos_pv_export") => net.min(0.0) + watts("chargeReserveW").min((-net).max(0.0)),
                    Some(other) => panic!("Regel {other} hier nicht erwartet: {rule}"),
                };
                let wanted = (target - net).clamp(-6000.0, 6000.0) / 4.0;
                // Energie am Akku [Wh], begrenzt durch 10 … 100 %.
                let stored = if wanted > 0.0 { wanted * eta } else { wanted / eta };
                let stored = stored.clamp((10.0 - soc).min(0.0) * 294.0, (100.0 - soc) * 294.0);
                let ac = if stored > 0.0 { stored / eta } else { stored * eta };
                let grid = net / 4.0 + ac;
                soc += stored / 294.0;
                if ac < 0.0 && grid < -1e-6 {
                    out.battery_export += (-grid).min(-ac) / 1000.0;
                }
                if t >= 6.0 && grid > 0.0 {
                    *out.bought.entry(((self.tariff)(t % 24.0) * 100.0).round() as i64).or_default() += grid / 1000.0;
                    if ac > 0.0 {
                        out.charged.push((t, grid.min(ac) / 1000.0));
                    }
                }
                out.soc.push((t + 0.25, soc));
            }
            if rule["reserveHold"] == json!(true) {
                out.held.push(h);
            }
        }
        out
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Übersicht, kein Test"]
async fn uebersicht() {
    let cases: [(&str, Tariff, &str, &[i64]); 7] = [
        ("10/13/30", three_levels, "05:00", &[3600, 900]),
        ("16,5/26,5", night, "06:00", &[3600, 900]),
        ("Heat", heat, "06:00", &[3600, 900]),
        ("A Heat+Netze BW", heat_netze_bw, "06:00", &[3600, 900]),
        ("B Go+LVN", go_lvn, "06:00", &[3600, 900]),
        ("C Go+swa", go_swa, "06:00", &[900]),
        ("D fest", flat, "06:00", &[3600, 900]),
    ];
    for (name, tariff, from, rasters) in cases {
        for raster in rasters {
            for dryer in [None, Some(10.0), Some(16.0)] {
                let label = format!("{name} {} min {}", raster / 60, dryer.map_or("normal".into(), |d| format!("Trockner {d}")));
                day(tariff, *raster, soft(from), 50.0, dryer).await.line(&label);
            }
        }
    }
}

/// Rechenzeit eines Laufs mit 96 Viertelstunden je Modus.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Messung, kein Test"]
async fn laufzeit() {
    let mut window = soft("06:00");
    window["eosReserveMode"] = json!("window");
    for (name, reserve) in [("aus", json!({})), ("fest", window), ("weich", soft("06:00"))] {
        let mut plant = Plant::start(heat_netze_bw, 900, reserve).await;
        let mut times: Vec<f64> = (0..12)
            .map(|i| {
                let begin = std::time::Instant::now();
                plant.plan(DAY0 + i * 2 * HOUR, 40.0 + i as f64);
                begin.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let peak = status.lines().find(|l| l.starts_with("VmHWM")).unwrap_or_default();
        println!("{name}: Mitte {:.0} ms, höchstens {:.0} ms, {peak}", times[6], times[11]);
    }
}

/// Die Testtarife: Name, Tarif, Beginn des Fensters, Raster [s], höchster günstiger Preis [ct], günstige Zeit am Tag.
type Case = (&'static str, Tariff, &'static str, &'static [i64], f64, Option<(f64, f64)>);
const CASES: [Case; 6] = [
    ("10/13/30", three_levels, "05:00", &[3600, 900], 13.0, Some((11.0, 15.0))),
    ("Heat", heat, "06:00", &[3600, 900], 25.91, Some((12.0, 16.0))),
    ("A", heat_netze_bw, "06:00", &[3600, 900], 27.8, Some((10.0, 16.0))),
    ("B", go_lvn, "06:00", &[3600, 900], 28.33, Some((10.0, 15.0))),
    ("C", go_swa, "06:00", &[900], 25.0, None),
    ("16,5/26,5", night, "06:00", &[900], 16.5, None),
];

/// Punkt 1, normaler Tag: Die Reserve bleibt stehen, obwohl jede Stunde neu geplant wird, und das günstige Laden im Fenster
/// bleibt im Plan (#1689 fiel hier auf 26–40 %).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn normaler_tag_haelt_die_reserve() {
    for (name, tariff, from, rasters, cheap, _) in CASES {
        for raster in rasters {
            let d = day(tariff, *raster, soft(from), 50.0, None).await;
            assert!(d.lowest(6.0, 24.0) >= 49.5, "{name}/{raster}: {}", d.lowest(6.0, 24.0));
            assert!(d.charged_above(cheap) <= 0.0, "{name}/{raster}: teuer geladen: {}", d.charge_times());
        }
    }
    let d = day(three_levels, 3600, soft("05:00"), 50.0, None).await;
    assert!(d.charged_pct(11.0, 15.0) > 5.0, "mittags zu 13 ct: {}", d.charge_times());
}

/// Punkt 1, Trockner um 16 Uhr: Die teure Zeit kommt aus dem Akku, nachgeladen wird erst in der nächsten günstigen Zeit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trockner_nachmittags_wird_nachts_nachgeladen() {
    for (name, tariff, from, rasters, cheap, _) in CASES {
        for raster in rasters {
            let d = day(tariff, *raster, soft(from), 50.0, Some(16.0)).await;
            // In den teuersten Stunden nach 16 Uhr deckt der Akku die Last (3,5 % je Stunde), begrenzt nur durch seinen Stand.
            let evening: Vec<f64> = d.soc.iter().map(|(h, _)| *h).filter(|h| (16.0..24.0).contains(h)).collect();
            let dearest = evening.iter().map(|h| tariff(*h)).fold(0.0, f64::max);
            let hours: Vec<f64> = evening.into_iter().filter(|h| tariff(*h) == dearest).collect();
            let used: f64 = hours.iter().map(|h| d.at(*h) - d.at(h + d.slot_h)).sum();
            let needed = (hours.len() as f64 * d.slot_h * 3.5).min(10.0);
            assert!(used >= needed - 0.5, "{name}/{raster}: in der teuren Zeit gehalten: {used} von {needed} %");
            assert!(d.charged_pct(16.0, 24.0) <= 0.0 && d.charged_above(cheap) <= 0.0, "{name}/{raster}: {}", d.charge_times());
            assert!(d.lowest(16.0, 24.0) >= 37.5, "{name}/{raster}: nur der Trockner senkt: {}", d.lowest(16.0, 24.0));
            assert!(d.at(30.0) >= 49.5, "{name}/{raster}: morgens wieder voll: {}", d.at(30.0));
        }
    }
}

/// Punkt 1, Trockner um 10 Uhr: Gibt es mittags eine günstige Zeit, ist die Reserve danach wieder da.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trockner_vormittags_wird_mittags_nachgeladen() {
    for (name, tariff, from, rasters, cheap, noon) in CASES {
        for raster in rasters {
            let d = day(tariff, *raster, soft(from), 50.0, Some(10.0)).await;
            assert!(d.charged_above(cheap) <= 0.0, "{name}/{raster}: {}", d.charge_times());
            if let Some((begin, end)) = noon {
                assert!(d.charged_pct(begin, end) > 3.0, "{name}/{raster}: mittags nicht geladen: {}", d.charge_times());
                assert!(d.lowest(end, 24.0) >= 49.5, "{name}/{raster}: {}", d.lowest(end, 24.0));
            } else {
                assert!(d.charged_pct(10.0, 24.0) <= 0.0, "{name}/{raster}: {}", d.charge_times());
            }
        }
    }
}

/// Ohne Preisunterschied, der die Verluste deckt, wird nie aus dem Netz geladen, auch nicht nach dem Trockner. Gehalten
/// wird trotzdem.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ohne_lohnenden_preisunterschied_kein_netzladen() {
    for (name, tariff) in [("fest", flat as Tariff), ("30/30,5", nearly_flat)] {
        for raster in [3600, 900] {
            for dryer in [None, Some(10.0), Some(16.0)] {
                let d = day(tariff, raster, soft("06:00"), 50.0, dryer).await;
                let label = format!("{name}, {raster}, {dryer:?}");
                assert!(d.charged.is_empty(), "{label}: {}", d.charge_times());
                let lowest = if dryer.is_some() { 37.5 } else { 49.5 };
                assert!(d.lowest(0.0, 30.0) >= lowest, "{label}: {}", d.lowest(0.0, 30.0));
            }
        }
    }
}

/// Deckt nur ein Teil der Preise die Verluste, wird nur zu diesen geladen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geladen_wird_nur_zu_preisen_die_die_verluste_decken() {
    for start in [50.0, 30.0] {
        for dryer in [None, Some(10.0), Some(16.0)] {
            let d = day(small_steps, 900, soft("06:00"), start, dryer).await;
            assert!(d.charged_above(28.0) < 1e-6, "{start}, {dryer:?}: {}", d.charge_times());
        }
    }
}

/// Punkt 1, Neustart ohne letzten Plan: nie grundlos senken, nie teuer nachladen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neustart_senkt_nicht_und_laedt_nicht_teuer() {
    let until_midnight = |rows: &[Value], key: &str| -> Vec<f64> { rows[..33].iter().map(|r| r[key].as_f64().unwrap()).collect() };
    let start = DAY0 + 16 * HOUR;
    // Über der Reserve: Der Plan bleibt über ihr.
    let (_, rows) = Plant::start(night, 900, soft("06:00")).await.plan(start, 60.0);
    let soc = until_midnight(&rows, "battery1_soc_factor");
    assert!(soc.iter().all(|s| *s >= 0.495), "{soc:?}");
    // Darunter: halten, nicht zu 26,5 ct laden.
    let (_, rows) = Plant::start(night, 900, soft("06:00")).await.plan(start, 38.0);
    let soc = until_midnight(&rows, "battery1_soc_factor");
    assert!(soc.iter().all(|s| (0.375..=0.381).contains(s)), "{soc:?}");
    assert!(rows[56]["battery1_soc_factor"].as_f64().unwrap() >= 0.495, "um 6 Uhr wieder voll");
}

/// Einstellung → Planer → Lösung → Adapter → Regel: Wo der Plan nur wegen der Reserve hält, wird der geplante Bezug zur
/// Regel, weich wie fest. Halten für eine teurere Zeit gibt keine Reserve-Regel. Regeltakt: `dvhub-kern/tests/weiche_reserve.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn weich_haelt_den_geplanten_bezug() {
    let start = DAY0 + 16 * HOUR;
    for mode in ["soft", "window"] {
        let mut reserve = soft("06:00");
        reserve["eosReserveMode"] = json!(mode);
        let (out, rows) = Plant::start(night, 900, reserve).await.plan(start, 50.0);
        assert_eq!(rows[0]["battery1_discharge_allowed"], json!(1.0), "{mode}");
        assert_eq!(rows[0]["genetic_battery_reserve_hold_factor"], json!(1.0), "{mode}");
        assert!(out.native["objective"].get("reserve_penalty_eur").is_some());
        let held: Vec<&Value> = out.slots.iter().filter(|s| s["ts"].as_i64().unwrap() < start + 8 * HOUR).collect();
        assert_eq!(held.len(), 32, "{mode}: {held:?}");
        for s in held {
            assert_eq!((&s["reserveHold"], &s["closedLoopHold"], &s["powerW"]), (&json!(true), &json!(true), &json!(1000)), "{mode}");
        }
    }
    // 12 ct jetzt, 40 ct ab 18 Uhr: Der Akku wartet auf die teure Zeit, nicht auf die Reserve.
    let later: Tariff = |h| if between(h, 18.0, 22.0) { 40.0 } else { 12.0 };
    let (out, rows) = Plant::start(later, 900, soft("06:00")).await.plan(start, 50.0);
    assert_eq!(rows[0]["genetic_discharge_allowed_factor"], json!(0.0));
    assert_eq!(rows[0]["genetic_battery_reserve_hold_factor"], json!(0.0));
    assert!(!out.slots.iter().any(|s| s["ts"].as_i64() == Some(start) && s["reserveHold"] == json!(true)), "{:?}", out.slots[0]);
}

/// Weiche Reserve je Jahreszeit: Ein Dezember-Fenster mit eigenem Wert 50 % (globaler Wert 20 %, November-Fenster 80 %
/// davor) plant über den Tageslauf genau wie die Reserve 50 % ohne Monat, auch nach dem Trockner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn monatsfenster_mit_eigenem_wert_wie_globaler_wert() {
    let seasonal = json!({"eosReserveSocPct": 20, "eosReserveWindows": [
        {"start": "05:00", "end": "00:00", "month": 11, "value": 80},
        {"start": "05:00", "end": "00:00", "month": 12, "value": 50},
    ]});
    for dryer in [None, Some(16.0)] {
        let want = day(three_levels, 3600, soft("05:00"), 50.0, dryer).await;
        let got = day(three_levels, 3600, seasonal.clone(), 50.0, dryer).await;
        assert_eq!(got.soc.len(), want.soc.len());
        for ((h, a), (_, b)) in got.soc.iter().zip(&want.soc) {
            assert!((a - b).abs() < 1e-6, "{dryer:?} {h} Uhr: {a} statt {b}");
        }
        assert_eq!(got.charge_times(), want.charge_times(), "{dryer:?}");
    }
}

/// Ohne Reserve enthält die Lösung nichts davon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aus_bleibt_ohne_spalten() {
    let (out, rows) = Plant::start(night, 900, json!({"eosReserveMode": "soft"})).await.plan(DAY0, 50.0);
    assert!(rows[0].as_object().unwrap().keys().all(|k| !k.contains("battery_reserve") && k != "battery1_discharge_allowed"));
    assert!(out.native["objective"].get("reserve_penalty_eur").is_none());
}

fn off() -> Value {
    json!({})
}

const OPERATED: [(&str, Tariff, &str); 7] = [
    ("10/13/30", three_levels, "05:00"),
    ("16,5/26,5", night, "06:00"),
    ("Heat", heat, "06:00"),
    ("A", heat_netze_bw, "06:00"),
    ("B", go_lvn, "06:00"),
    ("C", go_swa, "06:00"),
    ("D", flat, "06:00"),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Übersicht, kein Test"]
async fn betrieb_uebersicht() {
    for (name, tariff, from) in OPERATED {
        for dryer in [None, Some(10.0), Some(16.0)] {
            for (mode, reserve) in [("aus", off()), ("weich", soft(from))] {
                let op = Operation { dryer, ..Operation::new(tariff, 900, reserve) };
                op.run().await.line(&format!("{name} {} {mode}", dryer.map_or("normal".into(), |d| format!("Trockner {d}"))));
            }
        }
    }
    for (name, tariff, from) in OPERATED {
        for (label, load_factor, pv_peak_w) in [("Last +20 %", 1.2, 0.0), ("Last -20 %", 0.8, 0.0), ("PV 6 kW", 1.0, 6000.0)] {
            for (mode, reserve) in [("aus", off()), ("weich", soft(from))] {
                let op = Operation { load_factor, pv_peak_w, ..Operation::new(tariff, 900, reserve) };
                op.run().await.line(&format!("{name} {label} {mode}"));
            }
        }
    }
}

/// Betrieb, normaler Tag: Die Reserve bleibt auch am Gerät stehen. Die 50 W Abstand zehren wenige Prozent; bei festem
/// Preis mehr, weil nachts nichts nachgeladen wird.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn betrieb_normaler_tag_bleibt_nahe_am_plan() {
    for (name, tariff, from) in OPERATED {
        let d = Operation::new(tariff, 900, soft(from)).run().await;
        let lowest = if name == "D" { 45.0 } else { 47.0 };
        assert!(d.lowest(6.0, 24.0) >= lowest, "{name}: {}", d.lowest(6.0, 24.0));
        assert!(d.battery_export < 1e-6, "{name}: Akku speist {} kWh ein", d.battery_export);
    }
}

/// Betrieb ohne lohnenden Preisunterschied: kein Netzladen, weder normal noch nach dem Trockner noch bei anderer Last.
/// Mit PV-Überschuss füllt PV die Reserve.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn betrieb_fester_preis_laedt_nur_aus_pv() {
    for (name, tariff) in [("fest", flat as Tariff), ("30/30,5", nearly_flat)] {
        for (dryer, load_factor, pv_peak_w) in
            [(None, 1.0, 0.0), (Some(10.0), 1.0, 0.0), (Some(16.0), 1.0, 0.0), (None, 1.2, 0.0), (None, 0.8, 0.0), (Some(8.0), 1.0, 6000.0)]
        {
            let op = Operation { dryer, load_factor, pv_peak_w, ..Operation::new(tariff, 900, soft("06:00")) };
            let d = op.run().await;
            let label = format!("{name}, Trockner {dryer:?}, Last {load_factor}, PV {pv_peak_w}");
            assert!(d.charged_kwh() < 1e-6, "{label}: {:?}", d.charged);
            if pv_peak_w > 0.0 {
                assert!(d.at(8.0) < 40.0 && d.at(15.0) >= 50.0, "{label}: 8 Uhr {}, 15 Uhr {}", d.at(8.0), d.at(15.0));
            }
        }
    }
}

/// Betrieb, Trockner um 16 Uhr: In der teuersten Zeit danach hält keine Regel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn betrieb_nach_dem_trockner_haelt_die_teuerste_zeit_nicht() {
    for (name, tariff, from, dearest) in
        [("Heat", heat as Tariff, "06:00", (18.0, 21.0)), ("A", heat_netze_bw, "06:00", (18.0, 21.0)), ("C", go_swa, "06:00", (17.0, 19.0))]
    {
        let op = Operation { dryer: Some(16.0), ..Operation::new(tariff, 900, soft(from)) };
        let d = op.run().await;
        assert!(!d.held.iter().any(|h| between(*h, dearest.0, dearest.1)), "{name}: gehalten {:?}", d.held);
        assert!(!d.charged.iter().any(|(h, _)| between(*h, 16.0, 24.0)), "{name}: {:?}", d.charged);
    }
}

/// Last 20 % neben der Prognose und ein PV-Tag: nichts schaukelt sich auf, der Akku speist nicht ein, und geladen wird
/// nur in der günstigen Zeit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn betrieb_mit_abweichender_last_und_pv() {
    for (load_factor, pv_peak_w, lowest) in [(1.2, 0.0, 34.0), (0.8, 0.0, 47.0), (1.0, 3000.0, 47.0), (1.0, 6000.0, 47.0)] {
        for (name, tariff, cheap) in [("16,5/26,5", night as Tariff, 16.5), ("A", heat_netze_bw, 27.8), ("D", flat, 33.0)] {
            let op = Operation { load_factor, pv_peak_w, ..Operation::new(tariff, 900, soft("06:00")) };
            let d = op.run().await;
            let label = format!("{name}, Last {load_factor}, PV {pv_peak_w}");
            assert!(d.battery_export < 1e-6, "{label}: Akku speist {} kWh ein", d.battery_export);
            // Bei festem Preis lädt nachts nichts nach, was die 50 W Abstand zehren, und vor einem PV-Tag, dessen
            // Überschuss sonst nicht in den Akku passt, weicht die Reserve.
            let lowest = match (name, pv_peak_w) {
                ("D", 6000.0) => 40.0,
                ("D", _) => lowest - 2.0,
                _ => lowest,
            };
            assert!(d.lowest(6.0, 24.0) >= lowest, "{label}: {}", d.lowest(6.0, 24.0));
            assert!(d.charged.iter().all(|(h, kwh)| tariff(h % 24.0) <= cheap || *kwh < 1e-6), "{label}: teuer geladen {:?}", d.charged);
        }
    }
}

/// Der manuelle Wert gilt in ct/kWh in DVhub, in EUR/kWh in OHMRAKEL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reservewert_steuert_nur_den_zusaetzlichen_netzbezug() {
    for (value, charge) in [(Value::Null, false), (json!(0), false), (json!(8), false), (json!(20), true)] {
        let mut cfg = soft("06:00");
        cfg["eosReserveValueCtKwh"] = value.clone();
        let mut plant = Plant::start(|_| 10.0, 3600, cfg).await;
        plant.forecasts = forecasts(|_| 10.0, 0.0);
        let (_, rows) = plant.plan(DAY0, 20.0);
        let soc = rows[6]["battery1_soc_factor"].as_f64().unwrap();
        assert_eq!(soc >= 0.49, charge, "Reservewert {value}, SoC um 6 Uhr {soc}");
        if !charge {
            assert!(rows.iter().all(|r| r["genetic_ac_charge_factor"].as_f64().unwrap() == 0.0));
        }
    }
}

/// 29 ct sind als reine Nachladung für die Reserve zu teuer, vor der 40-ct-Spitze aber wirtschaftlich.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guenstiger_bezug_vor_preisspitze_bleibt_moeglich() {
    fn price(h: f64) -> f64 {
        if h < 5.0 {
            20.0
        } else if h < 10.0 {
            29.0
        } else if between(h, 17.0, 21.0) {
            40.0
        } else {
            30.0
        }
    }
    let mut totals = Vec::new();
    for config in [off(), soft("05:00")] {
        let (_, rows) = Plant::start(price, 3600, config).await.plan(DAY0 + 6 * HOUR, 10.0);
        let rates: Vec<_> = rows[..18].iter().map(|row| row["genetic_ac_charge_factor"].as_f64().unwrap()).collect();
        assert!(rates[..4].iter().sum::<f64>() > 0.0, "{rates:?}");
        totals.push(rates.iter().sum::<f64>());
    }
    assert!((totals[0] - totals[1]).abs() <= 0.5, "{totals:?}");
}
