//! Netzstrom-Zähler (`createGridShareTracker`) – Node-Tests von Hand portiert.
//!
//! Der Hook kann den Tracker nicht umhüllen (er liest und schreibt Dateien), darum stehen hier die Node-Fälle aus
//! `test/grid-share.test.js`, `test/grid-share-cap-m21.test.js`, `test/grid-share-netzstrom-zuerst.test.js` (und der
//! Tracker-Teil von `test/grid-share-poll.test.js`) mit denselben Eingaben und Prüfungen. Eine kleine Schale im
//! Speicher führt die [`Effect`]s aus wie Node seine Dateien: Zustand atomar ersetzen, Protokoll anhängen, Log,
//! `onLockChange`. Uhrzeiten, die Node aus `Date.now()` nimmt, sind hier fest (gleiche Abstände).

use dvhub_config::js::{stringify, to_number, truthy};
use dvhub_control::grid_share_tracker::{
    Effect, LiveSummary, PROTOCOL_MAX_LINES, ResetOutcome, TickInput, Tracker, TrackerOptions, display_limit, protocol_csv, read_protocol,
};
use serde_json::{Value, json};

/// Feste Stelle für Node-Tests mit `Date.now()`.
const NOW: f64 = 1_795_000_000_000.0;

fn ms(iso: &str) -> f64 {
    let v = dvhub_control::tz::days_from_civil(
        iso[0..4].parse().expect("Testdaten"),
        iso[5..7].parse().expect("Testdaten"),
        iso[8..10].parse().expect("Testdaten"),
    ) as f64
        * 86_400_000.0;
    let h: f64 = iso[11..13].parse().expect("Testdaten");
    let m: f64 = iso[14..16].parse().expect("Testdaten");
    let s: f64 = iso[17..19].parse().expect("Testdaten");
    v + (h * 3600.0 + m * 60.0 + s) * 1000.0
}

#[track_caller]
fn near(a: f64, b: f64, eps: f64) {
    assert!((a - b).abs() <= eps, "{a} ≈ {b} (±{eps})");
}

fn g(v: &Value, path: &str) -> Value {
    path.split('.').fold(v.clone(), |acc, k| acc.get(k).cloned().unwrap_or(Value::Null))
}

fn f(v: &Value, path: &str) -> f64 {
    g(v, path).as_f64().unwrap_or_else(|| panic!("{path} keine Zahl in {v}"))
}

/// Schale im Speicher: Datenverzeichnis mit Zustandsdatei und Protokoll, Log, `onLockChange`.
struct Shell {
    cfg: Value,
    t: Tracker,
    file: Option<String>,
    protocol: String,
    logs: Vec<(String, Value, Option<String>)>,
    changes: Vec<bool>,
}

impl Shell {
    fn start(cfg: Value, file: Option<String>, protocol: String, now: f64, read_only: bool) -> Self {
        let (t, fx) = Tracker::new(file.as_deref(), now, TrackerOptions { read_only, ..Default::default() });
        let mut s = Shell { cfg, t, file, protocol, logs: Vec::new(), changes: Vec::new() };
        s.run(fx, now);
        s
    }

    fn new(cfg: Value) -> Self {
        Self::start(cfg, None, String::new(), NOW, false)
    }

    /// Node `trackerWith(dir, gridWh)`: gespeicherter Stand (gesperrt), wie nach einem Neustart auf der Anlage.
    fn with(cfg: Value, grid_wh: f64) -> Self {
        let file = stringify(Some(&json!({ "version": 1, "gridWh": grid_wh, "locked": true }))) + "\n";
        Self::start(cfg, Some(file), String::new(), NOW, false)
    }

    /// Neuer Prozess auf demselben Datenverzeichnis.
    fn restart(&self, cfg: Value, read_only: bool) -> Self {
        Self::start(cfg, self.file.clone(), self.protocol.clone(), NOW, read_only)
    }

    fn run(&mut self, fx: Vec<Effect>, now: f64) {
        for e in fx {
            match e {
                Effect::Persist(v) => {
                    self.file = Some(stringify(Some(&v)) + "\n");
                    self.t.persisted(now);
                }
                Effect::Protocol(v) => {
                    self.protocol.push_str(&stringify(Some(&v)));
                    self.protocol.push('\n');
                }
                Effect::Log { event, data, level } => self.logs.push((event.into(), data, level.map(Into::into))),
                Effect::LockChange { locked, .. } => self.changes.push(locked),
            }
        }
    }

    /// Node `t.tick({...})` mit dem Messwert als JSON.
    fn tick(&mut self, j: Value) -> LiveSummary {
        let n = |k: &str| match j.get(k) {
            None | Some(Value::Null) => None,
            Some(x) => Some(to_number(Some(x))),
        };
        let input = TickInput {
            now_ms: n("nowMs").expect("nowMs"),
            victron: j.get("victron"),
            soc_pct: n("socPct"),
            capacity_wh: n("capacityWh"),
            floor_pct: n("floorPct"),
            capacity_missing: j.get("capacityMissing") == Some(&Value::Bool(true)),
            second_battery_stale: truthy(j.get("secondBatteryStale")),
            second_inverter_missing: truthy(j.get("secondInverterMissing")),
            mono_ms: n("monoMs"),
        };
        if self.t.needs_reload(input.now_ms) {
            let fx = self.t.reload(self.file.as_deref(), input.now_ms);
            self.run(fx, input.now_ms);
        }
        let cfg = self.cfg.clone();
        let (live, fx) = self.t.tick(&input, &cfg);
        self.run(fx, input.now_ms);
        live
    }

    /// Node `tickEverySecond(t, t0, fromS, toS, victron)`: Ladestand 50 %, 77 kWh.
    fn every_second(&mut self, t0: f64, from: i64, to: i64, victron: impl Fn(i64) -> Value) {
        for s in from..=to {
            self.tick(json!({ "nowMs": t0 + s as f64 * 1000.0, "victron": victron(s), "socPct": 50, "capacityWh": 77_000 }));
        }
    }

    fn summary(&self) -> Value {
        self.t.summary(&self.cfg)
    }

    fn grid(&self) -> f64 {
        f(&self.summary(), "gridWh")
    }

    fn locked(&self) -> bool {
        self.t.is_locked(&self.cfg)
    }

    fn reset(&mut self, reason: Value, actor: Value, now: f64) -> ResetOutcome {
        let cfg = self.cfg.clone();
        let (r, fx) = self.t.reset(Some(&reason), actor, now, &cfg);
        self.run(fx, now);
        r
    }

    fn persist(&mut self, now: f64) {
        if let Some(v) = self.t.persist_request() {
            self.run(vec![Effect::Persist(v)], now);
        }
    }

    fn protocol_lines(&self) -> Vec<Value> {
        read_protocol(&self.protocol, None)
    }

    fn csv(&self) -> String {
        protocol_csv(&read_protocol(&self.protocol, None))
    }

    fn log_count(&self, event: &str) -> usize {
        self.logs.iter().filter(|(e, ..)| e == event).count()
    }
}

fn berlin(optimizer: Value) -> Value {
    json!({ "optimizer": optimizer, "schedule": { "timezone": "Europe/Berlin" } })
}

fn locked_cfg() -> Value {
    berlin(json!({ "allowGridCharge": true, "gridChargeWithoutMispel": true }))
}

fn grid_in(w: f64, import: f64) -> Value {
    json!({ "gridToBatteryW": w, "gridImportW": import })
}

// ── test/grid-share.test.js ──────────────────────────────────────────────────

#[test]
fn netz_akku_hoechstens_der_echte_netzbezug() {
    let mut s = Shell::new(locked_cfg());
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(1_000.0, 0.0), "socPct": 50, "capacityWh": 77_000 }));
    assert_eq!(s.grid(), 0.0, "ohne Netzbezug kein Netzstrom");
    s.tick(json!({ "nowMs": NOW + 120_000.0, "victron": grid_in(6_000.0, 3_000.0), "socPct": 50, "capacityWh": 77_000 }));
    near(s.grid(), 50.0, 0.01);
}

#[test]
fn ohne_netzladen_erlaubt_echte_ladung_zaehlt_rauschen_nicht() {
    let mut s = Shell::new(berlin(json!({ "allowGridCharge": false })));
    let t0 = ms("2026-11-03T02:00:00Z");
    s.every_second(t0, 0, 600, |_| grid_in(80.0, 80.0));
    assert_eq!(s.grid(), 0.0, "80 W Pendeln zählt nicht");
    s.every_second(t0, 601, 660, |_| grid_in(12_000.0, 12_000.0));
    near(s.grid(), 200.0, 0.01);
    assert!(s.locked());
}

#[test]
fn netzladen_erlaubt_ohne_mispel_rauschen_sperrt_nicht() {
    let mut s = Shell::new(berlin(json!({ "allowGridCharge": true, "gridChargeWithoutMispel": false, "mispel": { "mode": "none" } })));
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    for i in 1..=200 {
        s.tick(json!({ "nowMs": NOW + f64::from(i) * 60_000.0, "victron": grid_in(2_000.0, 40.0), "socPct": 50, "capacityWh": 77_000 }));
    }
    assert_eq!(s.grid(), 0.0);
    assert!(!s.locked());
}

#[test]
fn kappung_sofort_mit_sicherem_ladestand_unsicherer_kappt_nicht() {
    let mut s = Shell::new(locked_cfg());
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 8_000 }));
    s.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 8_000 }));
    near(s.grid(), 200.0, 0.01);
    s.tick(json!({ "nowMs": NOW + 65_000.0, "victron": { "errors": { "soc": "timeout" } }, "socPct": 0, "capacityWh": 8_000 }));
    near(s.grid(), 200.0, 0.01);
    assert!(s.locked());
    s.tick(json!({ "nowMs": NOW + 70_000.0, "victron": {}, "socPct": 1, "capacityWh": 8_000 }));
    near(s.grid(), 80.0, 0.01);
    assert!(s.locked(), "zwischen 50 und 100 Wh bleibt die Sperre");
    s.tick(json!({ "nowMs": NOW + 75_000.0, "victron": {}, "socPct": 0, "capacityWh": 8_000 }));
    near(s.grid(), 0.0, 0.01);
    assert!(!s.locked(), "Sperre fällt bei leerem Akku (M10)");
}

#[test]
fn m10_knapp_unter_dem_boden_idle_sperre_faellt() {
    let mut s = Shell::new(locked_cfg());
    let p = |now: f64, v: Value, soc: f64| json!({ "nowMs": now, "victron": v, "socPct": soc, "capacityWh": 19_290, "floorPct": 11 });
    s.tick(p(NOW, json!({}), 50.0));
    s.tick(p(NOW + 60_000.0, grid_in(12_000.0, 12_000.0), 50.0));
    assert!(s.grid() > 100.0);
    assert!(s.locked(), "erst gesperrt");
    for i in 1..=8 {
        s.tick(p(NOW + 60_000.0 + f64::from(i) * 10_000.0, json!({}), 10.95));
    }
    near(s.grid(), 0.0, 0.01);
    assert!(!s.locked(), "Sperre gefallen (M10)");
}

#[test]
fn sperre_mit_hysterese() {
    let mut s = Shell::new(locked_cfg());
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 1.1, "capacityWh": 10_000 }));
    s.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(6_600.0, 6_600.0), "socPct": 1.1, "capacityWh": 10_000 }));
    assert!(s.locked());
    s.tick(json!({ "nowMs": NOW + 70_000.0, "victron": { "batteryDirectUseW": 10_800 }, "socPct": 1.1, "capacityWh": 10_000 }));
    assert!(s.grid() < 100.0 && s.grid() > 50.0, "{}", s.grid());
    assert!(s.locked(), "zwischen 50 und 100 Wh bleibt die Sperre");
    s.tick(json!({ "nowMs": NOW + 80_000.0, "victron": { "batteryDirectUseW": 18_000 }, "socPct": 1.1, "capacityWh": 10_000 }));
    assert!(!s.locked());
}

#[test]
fn zuruecksetzen_nur_ausdruecklich_mit_protokollzeile() {
    let mut s = Shell::new(locked_cfg());
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 77_000 }));
    assert!(s.locked());
    let r = s.reset(json!("Test"), json!("test"), NOW + 61_000.0);
    assert!(matches!(r, ResetOutcome::Ok { .. }));
    assert_eq!(s.grid(), 0.0);
    assert!(!s.locked());
    let reset = s.protocol_lines().into_iter().find(|l| l["event"] == "reset").expect("Protokollzeile");
    near(f(&reset, "gridKwh"), 0.2, 0.001);
    // Nachweis für den Direktvermarkter: Grund und Auslöser stehen auch im CSV.
    let csv = s.csv();
    let rows: Vec<&str> = csv.split('\n').collect();
    assert!(rows[0].ends_with(";Sperre gilt;Grund;Ausgelöst von"), "{}", rows[0]);
    assert!(rows.iter().any(|l| l.contains(";reset;") && l.ends_with(";Test;test")), "{csv}");
    // Freitext wird nie zur Formel und bricht keine Zeile.
    s.tick(json!({ "nowMs": NOW + 120_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 77_000 }));
    s.reset(json!("=HYPERLINK(\"http://x\")\rzwei"), json!("test"), NOW + 121_000.0);
    assert!(s.csv().contains("\"'=HYPERLINK(\"\"http://x\"\")\rzwei\""), "{}", s.csv());
    let mut ro = s.restart(locked_cfg(), true);
    assert_eq!(ro.reset(Value::Null, Value::Null, NOW + 122_000.0), ResetOutcome::ReadOnly, "nur der zählende Prozess");
}

#[test]
fn zaehler_integriert_sperrt_meldet_wechsel_und_uebersteht_neustart() {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-02T01:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": grid_in(0.0, 0.0), "socPct": 20, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": t0 + 30_000.0, "victron": grid_in(10_000.0, 10_000.0), "socPct": 20, "capacityWh": 77_000 }));
    assert!(!s.locked(), "30 s Netzladen sperrt noch nicht");
    let live = s.tick(json!({ "nowMs": t0 + 60_000.0, "victron": grid_in(10_000.0, 10_000.0), "socPct": 20, "capacityWh": 77_000 }));
    near(live.grid_wh, 166.67, 0.1);
    assert!(s.locked());
    assert_eq!(s.changes, [true]);
    assert!(s.logs.iter().any(|(e, d, _)| e == "grid_share_lock" && d["locked"] == true));

    // Neustart: neuer Zähler liest den gespeicherten Stand.
    let mut t2 = s.restart(locked_cfg(), false);
    near(t2.grid(), 166.67, 0.1);
    assert!(t2.locked());
    assert!(t2.file.is_some());
    assert_eq!(t2.protocol_lines()[0]["event"], "lock_on");

    t2.tick(json!({ "nowMs": t0 + 120_000.0, "victron": {}, "socPct": 20, "capacityWh": 77_000 }));
    for i in 1..=120 {
        t2.tick(json!({ "nowMs": t0 + 120_000.0 + f64::from(i) * 30_000.0, "victron": { "batteryDirectUseW": 20_000 }, "socPct": 0, "capacityWh": 77_000 }));
    }
    assert!(!t2.locked(), "Akku leer → Anteil weg → Sperre frei");
    let sum = t2.summary();
    assert!(f(&sum, "today.batteryToHomeFromGridKwh") > 0.16, "{sum}");
}

#[test]
fn luecken_hoechstens_60_s_tageswechsel_schreibt_tageszeile() {
    let mut s = Shell::new(locked_cfg());
    let a = ms("2026-11-02T20:00:00Z");
    s.tick(json!({ "nowMs": a, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": a + 2.0 * 3_600_000.0, "victron": grid_in(6_000.0, 6_000.0), "socPct": 50, "capacityWh": 77_000 }));
    near(s.grid(), 100.0, 0.01);
    s.tick(json!({ "nowMs": ms("2026-11-02T22:59:50Z"), "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": ms("2026-11-02T23:00:10Z"), "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    let day = s.protocol_lines().into_iter().find(|l| l["event"] == "day").expect("Tageszeile");
    assert_eq!(day["date"], "2026-11-02");
    near(f(&day, "gridToBatteryKwh"), 0.1, 0.001);
    assert_eq!(s.summary()["today"]["date"], "2026-11-03");
    let csv = s.csv();
    assert!(csv.split('\n').next().expect("Testdaten").starts_with("Zeit;Ereignis;Datum"));
    assert!(csv.contains("2026-11-02"));
}

#[test]
fn ohne_schreibrecht_liest_den_stand_aus_der_datei() {
    let mut w = Shell::new(locked_cfg());
    w.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    w.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 77_000 }));
    assert!(w.locked());
    let r = w.restart(locked_cfg(), true);
    assert!(r.locked());
    near(r.grid(), 200.0, 0.1);
}

#[test]
fn sperre_folgt_der_einstellung_mit_mispel_option() {
    let mut s = Shell::new(berlin(json!({ "allowGridCharge": true, "mispel": { "mode": "abgrenzung" } })));
    s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 50, "capacityWh": 77_000 }));
    s.tick(json!({ "nowMs": NOW + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 77_000 }));
    assert!(!s.locked());
    assert_eq!(s.summary()["applies"], false);
    near(s.grid(), 200.0, 0.1);
}

/// Node `charged200(dir)`: 200 Wh Netzstrom im Akku (Sperre an), Stempel frisch zu t0 + 60 s.
fn charged200() -> (Shell, f64) {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-02T08:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": {}, "socPct": 50, "capacityWh": 10_000 }));
    s.tick(json!({ "nowMs": t0 + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 10_000 }));
    near(s.grid(), 200.0, 0.01);
    assert!(s.locked());
    (s, t0 + 60_000.0)
}

#[test]
fn reproduktion_74_min_unsicher_bucht_nichts_ab() {
    let (mut s, t0) = charged200();
    let old = t0 - 60_000.0;
    for i in 1..=74 {
        s.tick(json!({
            "nowMs": t0 + f64::from(i) * 60_000.0, "socPct": 50, "capacityWh": 10_000,
            "victron": {
                "batteryDirectUseW": 6_000, "errors": { "batteryPowerW": "timeout", "soc": "timeout" },
                "fieldUpdatedAt": { "batteryPowerW": old, "soc": old }, "freeze": { "active": true },
            },
        }));
    }
    near(s.grid(), 200.0, 0.01);
    assert!(s.locked(), "Sperre darf bei unbekannter Entladung nicht fallen");
    assert_eq!(s.summary()["today"]["batteryToHomeFromGridKwh"], 0);
    assert_eq!(s.log_count("grid_share_uncertain"), 1, "einmal je Episode, nicht je Takt");
    assert_eq!(s.summary()["today"]["uncertainMinutes"], 74);
}

#[test]
fn jedes_unsicherheits_merkmal_allein_verhindert_abbuchen() {
    let cases: [(&str, fn(f64) -> Value); 7] = [
        (
            "Lesefehler Akkuleistung",
            |n| json!({ "errors": { "batteryPowerW": "timeout" }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } }),
        ),
        ("Lesefehler Ladestand", |n| json!({ "errors": { "soc": "timeout" }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } })),
        ("Einfrier-Wächter", |n| json!({ "freeze": { "active": true }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } })),
        (
            "Kreuzprobe widerspricht",
            |n| json!({ "sourceMismatch": { "active": true }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } }),
        ),
        ("Akkuleistung veraltet", |n| json!({ "fieldUpdatedAt": { "batteryPowerW": n - 120_000.0, "soc": n } })),
        ("Ladestand veraltet", |n| json!({ "fieldUpdatedAt": { "batteryPowerW": n, "soc": n - 120_000.0 } })),
        (
            "MQTT-Wert alt trotz frischem Abfrage-Stempel",
            |n| json!({ "fieldUpdatedAt": { "batteryPowerW": n, "soc": n }, "fieldSourceAt": { "batteryPowerW": n - 120_000.0 } }),
        ),
    ];
    for (name, flags) in cases {
        let (mut s, t0) = charged200();
        let n = t0 + 60_000.0;
        let mut v =
            json!({ "batteryDirectUseW": 6_000, "batteryToGridW": 3_000, "secondBatteryDirectUseW": 2_000, "secondBatteryToGridW": 2_000 });
        v.as_object_mut().expect("Testdaten").extend(flags(n).as_object().expect("Testdaten").clone());
        s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": v }));
        near(s.grid(), 200.0, 0.01);
        assert!(s.locked(), "{name}");
        assert_eq!(s.summary()["toHomeW"], 0, "{name}: keine Live-Leistung aus Netzstrom");
    }
    // Gegenprobe: dieselbe Entladung mit frischen Werten bucht ab.
    let (mut s, t0) = charged200();
    let n = t0 + 60_000.0;
    s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": {
        "batteryDirectUseW": 6_000, "secondBatteryDirectUseW": 2_000, "errors": {},
        "fieldUpdatedAt": { "batteryPowerW": n - 5_000.0, "soc": n - 5_000.0 }, "fieldSourceAt": { "batteryPowerW": n - 2_000.0 },
    } }));
    assert!(s.grid() < 200.0, "{}", s.grid());
}

#[test]
fn unsicher_zubuchen_zaehlt_weiter_ladestand_kappt_nicht() {
    let (mut s, t0) = charged200();
    let bad = |n: f64| json!({ "errors": { "soc": "timeout" }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } });
    let mut v = bad(t0 + 60_000.0);
    v.as_object_mut().expect("Testdaten").extend(grid_in(6_000.0, 6_000.0).as_object().expect("Testdaten").clone());
    s.tick(json!({ "nowMs": t0 + 60_000.0, "socPct": 50, "capacityWh": 10_000, "victron": v }));
    near(s.grid(), 300.0, 0.01);
    for i in 2..=6 {
        let n = t0 + f64::from(i) * 60_000.0;
        s.tick(json!({ "nowMs": n, "socPct": 0, "capacityWh": 10_000, "victron": bad(n) }));
    }
    near(s.grid(), 300.0, 0.01);
    assert_eq!(s.summary()["today"]["lossFromGridKwh"], 0);
}

#[test]
fn zweite_anlage_veraltet_nichts_abbuchen() {
    let (mut s, t0) = charged200();
    let n = t0 + 60_000.0;
    s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "secondBatteryStale": true,
        "victron": { "batteryDirectUseW": 6_000, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } } }));
    near(s.grid(), 200.0, 0.01);
}

#[test]
fn episode_im_zustand_auch_im_lesenden_prozess_weg_nach_dem_ende() {
    let (mut s, t0) = charged200();
    let bad = |n: f64| json!({ "errors": { "soc": "MQTT-Wert nicht verfügbar oder veraltet für: soc" }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } });
    let good = |n: f64| json!({ "errors": {}, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } });
    assert_eq!(s.summary()["uncertain"], Value::Null, "vorher nichts");
    s.tick(json!({ "nowMs": t0 + 30_000.0, "socPct": 6, "capacityWh": 10_000, "victron": bad(t0 + 30_000.0) }));
    let u = s.summary()["uncertain"].clone();
    assert_eq!(u["reasons"], json!(["soc_error"]));
    assert_eq!(u["since"], json!(dvhub_control::tz::iso_string(t0 + 30_000.0).expect("Testdaten")));
    s.persist(t0 + 30_000.0);
    let web = s.restart(json!({}), true);
    assert_eq!(web.summary()["uncertain"]["reasons"], json!(["soc_error"]), "Web-Prozess sieht es aus der Datei");
    for i in 1..=7 {
        let n = t0 + 30_000.0 + f64::from(i) * 10_000.0;
        s.tick(json!({ "nowMs": n, "socPct": 6, "capacityWh": 10_000, "victron": good(n) }));
    }
    assert_eq!(s.summary()["uncertain"], Value::Null, "nach 60 s sicherer Werte weg");
}

#[test]
fn neustart_alte_unsicherheit_verschwindet_mit_dem_ersten_sicheren_wert() {
    let (mut s, t0) = charged200();
    let n1 = t0 + 30_000.0;
    s.tick(json!({ "nowMs": n1, "socPct": 6, "capacityWh": 10_000, "victron": { "errors": { "soc": "x" }, "fieldUpdatedAt": { "batteryPowerW": n1, "soc": n1 } } }));
    s.persist(n1);
    let mut t2 = s.restart(json!({}), false);
    assert!(truthy(Some(&t2.summary()["uncertain"])), "aus der Datei geladen");
    let n2 = t0 + 40_000.0;
    t2.tick(json!({ "nowMs": n2, "socPct": 6, "capacityWh": 10_000, "victron": { "errors": {}, "fieldUpdatedAt": { "batteryPowerW": n2, "soc": n2 } } }));
    assert_eq!(t2.summary()["uncertain"], Value::Null);
}

#[test]
fn neustart_mit_anderer_ursache_ersetzt_die_alten_gruende() {
    let (mut s, t0) = charged200();
    let n1 = t0 + 30_000.0;
    s.tick(json!({ "nowMs": n1, "socPct": 6, "capacityWh": 10_000, "victron": { "errors": { "soc": "x" }, "fieldUpdatedAt": { "batteryPowerW": n1, "soc": n1 } } }));
    s.persist(n1);
    let mut t2 = s.restart(json!({}), false);
    let n2 = t0 + 40_000.0;
    t2.tick(json!({ "nowMs": n2, "socPct": 6, "capacityWh": 10_000, "victron": { "errors": { "batteryPowerW": "y" }, "fieldUpdatedAt": { "batteryPowerW": n2, "soc": n2 } } }));
    assert_eq!(t2.summary()["uncertain"]["reasons"], json!(["battery_power_error"]));
    assert_eq!(t2.summary()["uncertain"]["since"], json!(dvhub_control::tz::iso_string(n2).expect("Testdaten")));
}

#[test]
fn episode_ende_nach_60_s_tageszeile_und_csv_nennen_minuten() {
    let (mut s, t0) = charged200();
    let bad = |n: f64| json!({ "errors": { "batteryPowerW": "timeout" }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } });
    let good = |n: f64| json!({ "errors": {}, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } });
    s.tick(json!({ "nowMs": t0 + 30_000.0, "socPct": 50, "capacityWh": 10_000, "victron": bad(t0 + 30_000.0) }));
    s.tick(json!({ "nowMs": t0 + 40_000.0, "socPct": 50, "capacityWh": 10_000, "victron": good(t0 + 40_000.0) }));
    s.tick(json!({ "nowMs": t0 + 50_000.0, "socPct": 50, "capacityWh": 10_000, "victron": bad(t0 + 50_000.0) }));
    assert_eq!(s.log_count("grid_share_uncertain"), 1);
    let (_, d, l) = s.logs.iter().find(|(e, ..)| e == "grid_share_uncertain").expect("Testdaten");
    assert_eq!(d["reasons"], json!(["battery_power_error"]));
    assert_eq!(l.as_deref(), Some("warn"));
    for i in 1..=7 {
        let n = t0 + 50_000.0 + f64::from(i) * 10_000.0;
        s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": good(n) }));
    }
    assert_eq!(s.log_count("grid_share_uncertain_end"), 1);
    let n = ms("2026-11-02T23:00:10Z");
    s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": good(n) }));
    let day = s.protocol_lines().into_iter().find(|l| l["event"] == "day").expect("Tageszeile");
    assert!(f(&day, "uncertainMinutes") > 0.0, "{day}");
    assert!(s.csv().split('\n').next().expect("Testdaten").contains("Akkuwerte unsicher min"));
}

/// Tracker-Teil von „MQTT-Weg: der Poller merkt sich das Alter des MQTT-Werts …“ – den Poller (`polling.js`) gibt es
/// hier nicht; der Zustand ist der, den er laut Node-Test liefert (frischer Abfrage-Stempel, MQTT-Wert 10 min alt).
#[test]
fn mqtt_alter_wert_bucht_nicht_ab() {
    let mut s = Shell::new(locked_cfg());
    let n = NOW;
    let old = n - 600_000.0;
    s.tick(json!({ "nowMs": n - 60_000.0, "victron": {}, "socPct": 50, "capacityWh": 10_000 }));
    s.tick(json!({ "nowMs": n - 1.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 10_000 }));
    let victron = json!({
        "batteryPowerW": -6_000, "batteryDirectUseW": 6_000, "soc": 50, "errors": {},
        "fieldUpdatedAt": { "batteryPowerW": n, "soc": n }, "fieldSourceAt": { "batteryPowerW": old },
    });
    s.tick(json!({ "nowMs": n + 59_999.0, "victron": victron, "socPct": 50, "capacityWh": 10_000 }));
    near(s.grid(), 200.0, 0.01);
}

#[test]
fn alte_ladeleistung_bei_frischem_ladestand_wird_gekappt_und_ausgewiesen() {
    let (mut s, t0) = charged200();
    for i in 1..=360 {
        let n = t0 + f64::from(i) * 60_000.0;
        s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": {
            "gridToBatteryW": 6_000, "gridImportW": 1_000, "errors": { "batteryPowerW": "timeout" },
            "fieldUpdatedAt": { "batteryPowerW": t0, "soc": n } } }));
    }
    near(s.grid(), 5_000.0, 0.01);
    assert!(f(&s.summary(), "today.uncertainGridToBatteryKwh") > 0.0, "Zubuchen bei unsicheren Werten ist ausgewiesen");
}

#[test]
fn nie_groesser_als_die_akkukapazitaet_auch_ohne_ladestand() {
    let (mut s, t0) = charged200();
    for i in 1..=180 {
        s.tick(json!({ "nowMs": t0 + f64::from(i) * 60_000.0, "socPct": 50, "capacityWh": 10_000,
            "victron": { "gridToBatteryW": 6_000, "gridImportW": 6_000, "freeze": { "active": true } } }));
    }
    assert!(s.grid() <= 10_000.0 + 0.01, "{}", s.grid());
}

#[test]
fn einfrier_verdacht_verhindert_abbuchen() {
    let (mut s, t0) = charged200();
    let n = t0 + 60_000.0;
    s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": {
        "batteryDirectUseW": 6_000, "freezeSuspect": { "active": true }, "fieldUpdatedAt": { "batteryPowerW": n, "soc": n } } }));
    near(s.grid(), 200.0, 0.01);
}

#[test]
fn mqtt_wertalter_mit_eigener_frist() {
    let mut cfg = locked_cfg();
    cfg["victron"] = json!({ "telemetryMaxAgeMs": 20_000 });
    let mut s = Shell::new(cfg);
    let t0 = ms("2026-11-02T08:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": {}, "socPct": 50, "capacityWh": 10_000 }));
    s.tick(json!({ "nowMs": t0 + 60_000.0, "victron": grid_in(12_000.0, 12_000.0), "socPct": 50, "capacityWh": 10_000 }));
    let n = t0 + 120_000.0;
    s.tick(json!({ "nowMs": n, "socPct": 50, "capacityWh": 10_000, "victron": { "batteryDirectUseW": 6_000,
        "fieldUpdatedAt": { "batteryPowerW": n, "soc": n }, "fieldSourceAt": { "batteryPowerW": n - 2_000.0, "soc": n - 30_000.0 } } }));
    assert!(s.grid() < 200.0, "{}", s.grid());
}

#[test]
fn am_kapazitaetsdeckel_kappt_der_erste_frische_ladestand_sofort() {
    let (mut s, t0) = charged200();
    for i in 1..=120 {
        s.tick(json!({ "nowMs": t0 + f64::from(i) * 60_000.0, "socPct": 50, "capacityWh": 10_000,
            "victron": { "gridToBatteryW": 6_000, "gridImportW": 6_000, "errors": { "soc": "timeout" } } }));
    }
    near(s.grid(), 10_000.0, 0.01);
    s.tick(json!({ "nowMs": t0 + 121.0 * 60_000.0, "socPct": 50, "capacityWh": 10_000, "victron": grid_in(6_000.0, 6_000.0) }));
    near(s.grid(), 5_000.0, 0.01);
}

#[test]
fn echte_netzladung_zaehlt_egal_welche_freigabe() {
    for optimizer in [
        json!({ "allowGridCharge": true, "gridChargeWithoutMispel": false, "mispel": { "mode": "none" } }),
        json!({ "allowGridCharge": false }),
        json!({ "allowGridCharge": true, "gridChargeWithoutMispel": true }),
    ] {
        let mut s = Shell::new(berlin(optimizer.clone()));
        let t0 = ms("2026-11-03T02:00:00Z");
        s.every_second(t0, 0, 600, |_| grid_in(6_000.0, 6_500.0));
        near(s.grid(), 1_000.0, 2.0);
        assert!(s.locked(), "Akku-Einspeisung gesperrt: {optimizer}");
    }
}

#[test]
fn regelrauschen_zaehlt_nicht() {
    let mut s = Shell::new(berlin(json!({ "allowGridCharge": true, "gridChargeWithoutMispel": false, "mispel": { "mode": "none" } })));
    let t0 = ms("2026-11-03T08:00:00Z");
    for sec in 0..=3 * 3600 {
        let w = if sec % 300 < 5 { 2_000.0 } else { 90.0 + 50.0 * (sec as f64 / 7.0).sin() };
        s.tick(json!({ "nowMs": t0 + sec as f64 * 1000.0, "victron": grid_in(w, w), "socPct": 50, "capacityWh": 77_000 }));
    }
    assert_eq!(s.grid(), 0.0);
    assert!(!s.locked());
    assert!(f(&s.summary(), "today.filteredGridToBatteryKwh") > 0.2, "verworfen ausgewiesen");
    let before = s.grid();
    s.every_second(t0, 3 * 3600 + 1, 3 * 3600 + 20, |_| grid_in(2_000.0, 2_000.0));
    s.every_second(t0, 3 * 3600 + 21, 3 * 3600 + 80, |_| grid_in(60.0, 60.0));
    near(s.grid() - before, 2_000.0 * 21.0 / 3600.0, 0.6);
}

#[test]
fn laufende_netzladung_kurzer_einbruch_zaehlt_weiter_danach_ende() {
    let mut s = Shell::new(berlin(json!({ "allowGridCharge": false })));
    let t0 = ms("2026-11-03T02:00:00Z");
    s.every_second(t0, 0, 120, |_| grid_in(3_000.0, 3_000.0));
    s.every_second(t0, 121, 125, |_| grid_in(50.0, 50.0));
    s.every_second(t0, 126, 245, |_| grid_in(3_000.0, 3_000.0));
    near(s.grid(), 200.0 + 50.0 * 5.0 / 3600.0, 0.5);
    s.every_second(t0, 246, 300, |_| grid_in(60.0, 60.0));
    let at_end = s.grid();
    assert!(at_end - 200.0 < 0.6, "Nachlauf {}", at_end - 200.0);
    s.every_second(t0, 301, 400, |_| grid_in(60.0, 60.0));
    assert_eq!(s.grid(), at_end, "danach nichts mehr");
    s.every_second(t0, 401, 408, |_| grid_in(3_000.0, 3_000.0));
    s.every_second(t0, 411, 460, |_| grid_in(0.0, 0.0));
    assert_eq!(s.grid(), at_end);
}

#[test]
fn stockende_netzladung_25_s_an_1_s_aus_zaehlt() {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-03T10:00:00Z");
    s.every_second(t0, 0, 3600, |sec| if sec % 26 == 25 { grid_in(0.0, 0.0) } else { grid_in(500.0, 500.0) });
    near(s.grid(), 500.0 * 25.0 / 26.0, 3.0);
    assert!(s.locked());
}

#[test]
fn nach_einer_ladung_pendeln_mit_spitzen_zaehlt_nicht_weiter() {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-03T02:00:00Z");
    s.every_second(t0, 0, 60, |_| grid_in(3_000.0, 3_000.0));
    s.every_second(t0, 61, 61 + 3 * 3600, |sec| if sec % 25 == 0 { grid_in(160.0, 160.0) } else { grid_in(100.0, 100.0) });
    assert!(s.grid() < 51.5, "nur die Ladung und ein kurzer Nachlauf: {}", s.grid());
    assert!(!s.locked());
}

#[test]
fn reset_waehrend_unbestaetigter_ladung_nur_energie_danach() {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-03T02:00:00Z");
    s.every_second(t0, 0, 8, |_| grid_in(6_000.0, 6_000.0));
    assert_eq!(s.grid(), 0.0, "noch vorgemerkt (8 s, Anlauf)");
    s.reset(json!("Test"), Value::Null, t0 + 8_500.0);
    s.every_second(t0, 9, 68, |_| grid_in(6_000.0, 6_000.0));
    near(s.grid(), 6_000.0 * 60.0 / 3600.0, 0.5);
}

#[test]
fn stockende_netzladung_40_prozent_einschaltzeit_zaehlt() {
    let mut s = Shell::new(locked_cfg());
    let t0 = ms("2026-11-03T10:00:00Z");
    s.every_second(t0, 0, 3600, |sec| if sec % 30 < 12 { grid_in(3_000.0, 3_000.0) } else { grid_in(0.0, 0.0) });
    near(s.grid(), 3_000.0 * 0.4, 30.0);
}

#[test]
fn protokoll_csv_enthaelt_alle_zeilen() {
    let mut text = String::new();
    for i in 0..6_000 {
        let ts = dvhub_control::tz::iso_string(ms("2026-01-01T00:00:00Z") + f64::from(i) * 60_000.0).expect("Testdaten");
        text.push_str(&stringify(Some(&json!({ "ts": ts, "event": if i % 2 == 1 { "lock_on" } else { "lock_off" }, "gridKwh": i }))));
        text.push('\n');
    }
    let s = Shell::start(json!({}), None, text, NOW, false);
    let csv = s.csv();
    let rows: Vec<&str> = csv.trim().split('\n').collect();
    assert_eq!(rows.len(), 6_001, "Kopfzeile + alle 6000 Einträge");
    assert!(rows[1].starts_with("2026-01-01T00:00:00"));
    assert_eq!(read_protocol(&s.protocol, Some(display_limit(Some(10.0)))).len(), 10, "die Anzeige bleibt begrenzt");
    assert_eq!(read_protocol(&s.protocol, Some(display_limit(None))).len(), 500);
    assert_eq!(read_protocol(&s.protocol, Some(display_limit(Some(f64::INFINITY)))).len(), PROTOCOL_MAX_LINES);
}

// ── test/grid-share-cap-m21.test.js ──────────────────────────────────────────

const SUNGROW_SOC: f64 = 14.99;

fn sungrow(now: f64, victron: Value, soc: f64) -> Value {
    json!({ "nowMs": now, "victron": victron, "socPct": soc, "floorPct": 11, "capacityWh": 19_290 })
}

fn sungrow_stored_wh() -> f64 {
    (14.99 - 11.0) / 100.0 * 19_290.0
}

#[test]
fn m21_sungrow_feld_erster_abgleich_kappt_auf_den_inhalt() {
    let mut s = Shell::with(locked_cfg(), 926.0);
    s.tick(sungrow(ms("2026-11-19T09:00:00Z"), json!({ "batteryChargeW": 0 }), SUNGROW_SOC));
    let sum = s.summary();
    near(f(&sum, "gridWh"), sungrow_stored_wh(), 0.01);
    assert!(f(&sum, "gridKwh") <= f(&sum, "storedKwh"), "{sum}");
    assert_eq!(sum["sharePct"], 100);
    near(f(&sum, "today.lossFromGridKwh"), (926.0 - sungrow_stored_wh()) / 1000.0, 0.001);
    assert!(s.locked(), "der ganze Inhalt ist Netzstrom — die Sperre bleibt");
    let capped: Vec<_> = s.logs.iter().filter(|(e, ..)| e == "grid_share_capped").collect();
    assert_eq!(capped.len(), 1, "spürbare Kappung steht im Protokoll");
    near(f(&capped[0].1, "lostKwh"), 0.156, 0.001);
}

#[test]
fn m21_nebeling_feld_unsicher_kappt_nicht_der_erste_sichere_wert_schon() {
    let mut s = Shell::with(locked_cfg(), 1_875.0);
    let t0 = ms("2026-11-19T03:00:00Z");
    let p = |n: f64, soc_at: f64| json!({ "nowMs": n, "victron": { "fieldUpdatedAt": { "batteryPowerW": n, "soc": soc_at } }, "socPct": 11, "floorPct": 10, "capacityWh": 100_000 });
    for sec in (0..=600).step_by(10) {
        let n = t0 + f64::from(sec) * 1000.0;
        s.tick(p(n, n - 120_000.0));
    }
    near(s.grid(), 1_875.0, 0.01);
    assert_eq!(s.summary()["today"]["lossFromGridKwh"], 0, "unsicher: nichts gekappt");
    let n = t0 + 610_000.0;
    s.tick(p(n, n));
    near(s.grid(), 1_000.0, 0.01);
    assert!(f(&s.summary(), "gridKwh") <= f(&s.summary(), "storedKwh"));
    near(f(&s.summary(), "today.lossFromGridKwh"), 0.875, 0.001);
}

#[test]
fn m21_sperre_faellt_sobald_der_inhalt_unter_release_liegt() {
    let mut s = Shell::with(locked_cfg(), 926.0);
    let t0 = ms("2026-11-19T18:00:00Z");
    s.tick(sungrow(t0, json!({}), SUNGROW_SOC));
    assert!(s.locked());
    let mut soc = 14.99;
    let mut sec = 0.0;
    while (soc - 11.0) / 100.0 * 19_290.0 >= 50.0 {
        sec += 10.0;
        soc -= 1_000.0 * 10.0 / 3_600.0 / 19_290.0 * 100.0;
        s.tick(sungrow(t0 + sec * 1000.0, json!({ "batteryDirectUseW": 1_000 }), soc));
    }
    assert!(s.grid() < 50.0, "{}", s.grid());
    assert!(!s.locked(), "Inhalt unter 50 Wh → Sperre frei");
}

#[test]
fn m21_ladestand_auf_den_boden_netzanteil_0_hinweis() {
    let mut s = Shell::with(locked_cfg(), 926.0);
    let n = ms("2026-11-19T21:00:00Z");
    s.tick(sungrow(n, json!({}), 11.0));
    near(s.grid(), 0.0, 0.01);
    assert!(!s.locked());
    assert_eq!(s.summary()["floorResetAt"], json!(dvhub_control::tz::iso_string(n).expect("Testdaten")));
    assert_eq!(s.log_count("grid_share_floor_reset"), 1);
}

#[test]
fn m21_kleiner_rest_am_boden_hinweis_ohne_log() {
    let mut s = Shell::with(locked_cfg(), 40.0);
    let n = ms("2026-11-19T22:00:00Z");
    s.tick(sungrow(n, json!({}), 11.0));
    near(s.grid(), 0.0, 0.01);
    let iso = json!(dvhub_control::tz::iso_string(n).expect("Testdaten"));
    assert_eq!(s.summary()["floorResetAt"], iso);
    assert_eq!(s.log_count("grid_share_floor_reset") + s.log_count("grid_share_capped"), 0);
    s.tick(sungrow(n + 1000.0, grid_in(3_000.0, 3_000.0), 11.0));
    assert_eq!(s.summary()["floorResetAt"], iso, "laufende Netzladung am Boden: kein neuer Hinweis je Takt");
}

/// Grenze der Log-Schwelle: genau 50 Wh Kappung stehen im Log (Node `capLossWh >= GRID_SHARE_RELEASE_WH`), 49,9 nicht.
/// Kein Node-Fall trifft die Grenze; ohne diesen Test bliebe `>=` → `>` unentdeckt.
#[test]
fn m21_kappung_genau_50_wh_steht_im_log() {
    for (grid, logged) in [(150.0, 1), (149.9, 0)] {
        let mut s = Shell::with(locked_cfg(), grid);
        s.tick(json!({ "nowMs": NOW, "victron": {}, "socPct": 1, "capacityWh": 10_000 }));
        near(s.grid(), 100.0, 1e-9);
        assert_eq!(s.log_count("grid_share_capped"), logged, "Kappung {} Wh", grid - 100.0);
    }
}

#[test]
fn m21_ohne_akkukapazitaet_keine_kappung() {
    let mut s = Shell::with(locked_cfg(), 926.0);
    s.tick(json!({ "nowMs": ms("2026-11-19T09:00:00Z"), "victron": {}, "socPct": 14.99, "floorPct": 11, "capacityWh": null, "capacityMissing": true }));
    near(s.grid(), 926.0, 0.01);
}

// ── test/grid-share-netzstrom-zuerst.test.js (Tracker-Fälle) ─────────────────

#[test]
fn zaehler_3_kwh_eine_stunde_ins_haus_sperre_faellt() {
    let mut s = Shell::with(locked_cfg(), 3_000.0);
    let t0 = ms("2026-11-20T00:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": {}, "socPct": 90, "capacityWh": 30_000 }));
    assert!(s.locked(), "vorher gesperrt");
    for sec in (10..=3_600).step_by(10) {
        let sec = f64::from(sec);
        s.tick(json!({ "nowMs": t0 + sec * 1000.0, "victron": { "batteryDirectUseW": 3_000 }, "socPct": 90.0 - 10.0 * sec / 3_600.0, "capacityWh": 30_000 }));
    }
    let sum = s.summary();
    near(f(&sum, "gridWh"), 0.0, 0.5);
    assert!(!s.locked(), "Netzstrom im Haus verbraucht → Sperre frei");
    near(f(&sum, "today.batteryToHomeFromGridKwh"), 3.0, 0.001);
    assert_eq!(sum["today"]["lossFromGridKwh"], 0, "kein Verlust");
    assert!(s.protocol_lines().iter().any(|e| e["event"] == "lock_off"), "Sperrwechsel steht im Nachweis");
}

#[test]
fn live_leistung_folgt_der_regel() {
    let mut s = Shell::with(locked_cfg(), 3_000.0);
    let t0 = ms("2026-11-20T01:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": {}, "socPct": 80, "capacityWh": 30_000 }));
    s.tick(json!({ "nowMs": t0 + 10_000.0, "victron": { "batteryDirectUseW": 3_000, "batteryToGridW": 2_000 }, "socPct": 80, "capacityWh": 30_000 }));
    assert_eq!(s.summary()["toHomeW"], 3_000, "die Hausentladung kommt ganz aus dem Netzstrom");
    assert_eq!(s.summary()["toGridW"], 0, "die Einspeisung kommt aus dem PV-Teil");
}

#[test]
fn live_leistung_netzstrom_aufgebraucht() {
    let mut s = Shell::with(locked_cfg(), 5.0);
    let t0 = ms("2026-11-20T02:00:00Z");
    s.tick(json!({ "nowMs": t0, "victron": {}, "socPct": 80, "capacityWh": 30_000 }));
    s.tick(json!({ "nowMs": t0 + 10_000.0, "victron": { "batteryDirectUseW": 3_000 }, "socPct": 80, "capacityWh": 30_000 }));
    assert_eq!(s.summary()["toHomeW"], 1_800);
    s.tick(json!({ "nowMs": t0 + 20_000.0, "victron": { "batteryDirectUseW": 3_000 }, "socPct": 80, "capacityWh": 30_000 }));
    assert_eq!(s.summary()["gridWh"], 0);
    assert_eq!(s.summary()["toHomeW"], 0);
}

// ── Tracker-Teil von test/grid-share-poll.test.js (Befund 3) ──────────────────

/// Kapazität fehlt → keine Kappung, kein Abbuchen, Sperre bleibt, Meldung einmal; nachgetragen → Meldung endet.
#[test]
fn kapazitaet_fehlt_dann_nachgetragen() {
    let mut s = Shell::new(locked_cfg());
    let t0 = NOW;
    let missing = |n: f64, v: Value| json!({ "nowMs": n, "victron": v, "socPct": null, "capacityWh": null, "capacityMissing": true });
    s.tick(missing(t0, json!({})));
    for i in 1..=120 {
        s.tick(missing(t0 + f64::from(i) * 60_000.0, grid_in(10_000.0, 10_000.0)));
    }
    for i in 121..=180 {
        s.tick(missing(t0 + f64::from(i) * 60_000.0, json!({ "batteryToGridW": 6_000 })));
    }
    let sum = s.summary();
    assert!(f(&sum, "gridWh") >= 19_900.0, "Netzstrom bleibt gezählt: {sum}");
    assert_eq!(sum["locked"], true);
    assert_eq!(sum["capacityMissing"], true);
    assert_eq!(sum["sharePct"], Value::Null, "ohne Kapazität kein Anteil");
    assert_eq!(s.log_count("grid_share_capacity_missing"), 1, "einmal gemeldet");
    s.tick(json!({ "nowMs": t0 + 181.0 * 60_000.0, "victron": {}, "socPct": 70, "capacityWh": 40_000 }));
    assert_eq!(s.summary()["capacityMissing"], false);
    assert_eq!(s.log_count("grid_share_capacity_known"), 1);
}

// ── Zustandsdatei ────────────────────────────────────────────────────────────

/// Unlesbare Datei: laut melden, bei 0 anfangen; fehlende Datei: still frisch. Rund: geschrieben = gelesen.
#[test]
fn zustandsdatei_unlesbar_fehlend_und_rund() {
    for bad in ["{kaputt", "null", "[]", "{\"gridWh\":\"x\"}", "{\"version\":1}"] {
        let s = Shell::start(locked_cfg(), Some(bad.into()), String::new(), NOW, false);
        assert_eq!(s.log_count("grid_share_state_unreadable"), 1, "{bad}");
        assert_eq!(s.logs[0].2.as_deref(), Some("error"));
        assert_eq!(s.grid(), 0.0);
    }
    let s = Shell::start(locked_cfg(), None, String::new(), NOW, false);
    assert!(s.logs.is_empty());
    assert_eq!(s.summary()["since"], json!(dvhub_control::tz::iso_string(NOW).expect("Testdaten")));

    let (mut s, t0) = charged200();
    s.tick(json!({ "nowMs": t0 + 30_000.0, "socPct": 6, "capacityWh": 10_000, "victron": { "errors": { "soc": "x" } } }));
    s.persist(t0 + 30_000.0);
    let file = s.file.clone().expect("Testdaten");
    let again = s.restart(locked_cfg(), false);
    let mut again = again;
    again.persist(t0 + 30_000.0);
    assert_eq!(again.file.as_deref(), Some(file.as_str()), "Zustand rund");
    assert_eq!(again.summary(), s.summary(), "gleiche Sicht nach Neustart");
    // Fremde Schlüssel bleiben erhalten (Node: `{...base, ...raw}`).
    let s = Shell::start(locked_cfg(), Some("{\"gridWh\":5,\"zukunft\":{\"a\":1}}".into()), String::new(), NOW, false);
    assert_eq!(s.t.persist_request().expect("Testdaten")["zukunft"], json!({ "a": 1 }));
}

// ── Halbes Ersatzpaar aus Node (`slice(0, 200)`, P5-11) ──────────────────────

/// Node kürzt den Grund mit `slice(0, 200)` in UTF-16-Einheiten: 199 ASCII + Emoji ergibt ein einzelnes Surrogat,
/// das `JSON.stringify` als `\ud83d` schreibt und `JSON.parse` wieder liest. Die Zeile darf nicht wegfallen; das CSV ist Byte für Byte das, was Node als UTF-8 ausliefert (Surrogat → U+FFFD).
#[test]
fn protokollzeile_mit_halbem_ersatzpaar_bleibt_erhalten() {
    let a = "a".repeat(199);
    // Zeile wie Node 22 sie schreibt (`reset({ reason: 'a'.repeat(199) + '😀', actor: 'x' })` @8c0f34ea).
    let node = format!(r#"{{"ts":"2026-11-21T10:00:00.000Z","event":"reset","gridKwh":0.2,"reason":"{a}\ud83d","actor":"x"}}"#);
    let text = format!("{node}\n{{\"ts\":\"x\",\"event\":\"lock_off\",\"gridKwh\":0}}\n");
    let lines = read_protocol(&text, None);
    assert_eq!(lines.len(), 2, "die Reset-Zeile fällt nicht weg: {lines:?}");
    assert_eq!(lines[0]["reason"], json!(format!("{a}\u{fffd}")));
    assert_eq!(read_protocol(&text, Some(display_limit(Some(10.0)))).len(), 2, "auch in der Anzeige");
    // Node: `Buffer.from(protocolCsv(), 'utf8')` (routes-api.js `res.end`), gemessen mit Node 22.
    let row = format!("2026-11-21T10:00:00.000Z;reset;;;;;;;;;;;;;0,2;;;;{a}\u{fffd};x");
    assert_eq!(protocol_csv(&lines).split('\n').nth(1), Some(row.as_str()));
}

/// Zustandsdatei mit einzelnem Surrogat (nur von Hand erreichbar: Node schreibt keinen gekürzten Text hinein, reicht
/// fremde Schlüssel aber durch): Node liest sie, Rust darf den Zähler nicht verlieren (sonst fiele die Sperre).
#[test]
fn zustandsdatei_mit_halbem_ersatzpaar_behaelt_den_zaehler() {
    let file = r#"{"version":1,"gridWh":5000,"locked":true,"notiz":"b\ud83d"}"#.to_string() + "\n";
    let s = Shell::start(locked_cfg(), Some(file), String::new(), NOW, false);
    assert_eq!(s.log_count("grid_share_state_unreadable"), 0, "{:?}", s.logs);
    assert_eq!(s.grid(), 5000.0);
    assert!(s.locked());
    // Node schreibt `"b\ud83d"` zurück, Rust `"b\u{fffd}"` (P5-11).
    assert_eq!(s.t.persist_request().expect("Testdaten")["notiz"], json!("b\u{fffd}"));
}

/// Rust kürzt den Grund wie Node auf 200 UTF-16-Einheiten; ein dabei halbiertes Ersatzpaar wird U+FFFD (Node: das
/// einzelne Surrogat). So liest [`read_protocol`] die Rust-Zeile wie die Node-Zeile, und das CSV ist gleich.
#[test]
fn zuruecksetzen_kuerzt_wie_node_halbes_ersatzpaar_wird_fffd() {
    let mut s = Shell::new(locked_cfg());
    let a = "a".repeat(199);
    s.reset(json!(format!("{a}😀")), json!("x"), ms("2026-11-21T10:00:00Z"));
    let line = s.protocol.lines().next().expect("Protokollzeile").to_string();
    assert!(line.ends_with(&format!("\"reason\":\"{a}\u{fffd}\",\"actor\":\"x\"}}")), "{line}");
    let logged = s.logs.iter().find(|(e, ..)| e == "grid_share_reset").expect("Log");
    assert_eq!(logged.1["reason"], json!(format!("{a}\u{fffd}")));
    let row = format!("2026-11-21T10:00:00.000Z;reset;;;;;;;;;;;;;0;;;;{a}\u{fffd};x");
    assert_eq!(s.csv().split('\n').nth(1), Some(row.as_str()));
    // Ganzes Paar passt noch → bleibt; 200 ASCII davor → das Emoji fällt ganz weg (Node ebenso).
    let mut s = Shell::new(locked_cfg());
    s.reset(json!(format!("{}😀x", "a".repeat(198))), Value::Null, NOW);
    s.reset(json!(format!("{a}b😀")), Value::Null, NOW);
    let reasons: Vec<Value> = s.protocol_lines().iter().map(|l| l["reason"].clone()).collect();
    assert_eq!(reasons, [json!(format!("{}😀", "a".repeat(198))), json!(format!("{a}b"))]);
}

/// Zustand erst nach 60 s erneut schreiben (außer bei Sperrwechsel); scheitert das Schreiben (keine Quittung), wird
/// beim nächsten Messwert wieder geschrieben.
#[test]
fn schreiben_hoechstens_je_minute_und_nach_fehler_erneut() {
    let mut s = Shell::new(locked_cfg());
    let (_, fx) = s.t.tick(&TickInput { now_ms: NOW, ..Default::default() }, &locked_cfg());
    assert!(fx.iter().any(|e| matches!(e, Effect::Persist(_))), "neuer Tag → dirty → erster Schreibvorgang");
    // keine Quittung: nächster Messwert schreibt wieder
    let (_, fx) = s.t.tick(&TickInput { now_ms: NOW + 1000.0, ..Default::default() }, &locked_cfg());
    assert!(fx.iter().any(|e| matches!(e, Effect::Persist(_))));
    s.t.persisted(NOW + 1000.0);
    let v = json!({ "gridToBatteryW": 0, "batteryDirectUseW": 0 });
    let input = |n: f64| TickInput { now_ms: n, victron: Some(&v), ..Default::default() };
    let (_, fx) = s.t.tick(&input(NOW + 2000.0), &locked_cfg());
    assert!(fx.is_empty(), "nichts geändert, nichts zu schreiben: {fx:?}");
}
