//! SMA (aus der Gegenprüfung von 0923049f übernommen): geschlossener Regelkreis am nachgebildeten SMA-Bus. EINE FIFO, 10 s Pause ab Ende des letzten
//! Transfers, Poller liest erst den Zähler, dann SoC, Akku, PV A, PV B; veröffentlicht am Ende des Durchlaufs.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::JsResult;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

type Net = Box<dyn Fn(f64) -> f64 + Send + Sync>; // Last − PV am Hausanschluss (W) über der Zeit (s)

struct W {
    on: bool,
    wspt: f64,
    last_wspt_at: f64,
    grid: Option<(f64, f64)>,
    bat: Option<(f64, f64)>,
    writes: Vec<(f64, u64, i64)>,
}
struct Env {
    start: Instant,
    resp: f64,
    net: Net,
    w: Mutex<W>,
    bus: tokio::sync::Mutex<Option<Instant>>,
    /// Ab wann (s) die Einspeisesperre gilt.
    feed_in_ab: f64,
    /// Regler-Schrittweite (`None` = Vorgabe des Treibers).
    gain: Option<f64>,
}
impl Env {
    fn t(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
    fn bat(&self) -> f64 {
        let w = self.w.lock().unwrap();
        if w.on { -w.wspt } else { (-(self.net)(self.t())).clamp(-5000.0, 5000.0) }
    }
    fn grid(&self) -> f64 {
        (self.net)(self.t()) + self.bat()
    }
    async fn xfer<T>(&self, f: impl FnOnce() -> T) -> T {
        let mut g = self.bus.lock().await;
        if let Some(e) = *g {
            tokio::time::sleep_until(e + Duration::from_secs(10)).await;
        }
        tokio::time::sleep(Duration::from_secs_f64(self.resp)).await;
        let r = f();
        *g = Some(Instant::now());
        r
    }
    async fn poll(&self) {
        let g = self.xfer(|| (self.grid(), self.t())).await;
        let (_, b, _, _) = tokio::join!(self.xfer(|| ()), self.xfer(|| (self.bat(), self.t())), self.xfer(|| ()), self.xfer(|| ()));
        let mut w = self.w.lock().unwrap();
        w.grid = Some(g);
        w.bat = Some(b);
    }
}
#[async_trait]
impl HostEnv for Env {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        json!({
            "victron": {"host": "127.0.0.1", "port": 502, "unitId": 3, "timeoutMs": 5000, "requestPacing": {"minRequestGapMs": 10000}},
            "optimizer": {"maxChargeW": 5000, "maxDischargeW": 5000},
            "sma": {"controlEnabled": true, "alleinigerSteuerer": true},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sma-speedwire",
                "batteryLoop": self.gain.map_or(json!({}), |g| json!({"gain": g}))}}})
        .into()
    }
    fn now(&self) -> f64 {
        1_796_731_200_000.0 + self.mono_now()
    }
    fn mono_now(&self) -> f64 {
        1_000_000.0 + self.t() * 1000.0
    }
    fn halted(&self) -> bool {
        false
    }
    fn paused_at(&self) -> f64 {
        0.0
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        let t = self.t();
        let w = self.w.lock().unwrap();
        let v = |x: Option<(f64, f64)>| x.filter(|x| t - x.1 <= 240.0).map(|x| x.0);
        json!({"gridImportW": v(w.grid), "batteryW": v(w.bat), "gridAt": w.grid.map(|g| 1_796_732_200_000.0 + g.1 * 1000.0), "batteryAt": w.bat.map(|b| 1_796_732_200_000.0 + b.1 * 1000.0), "pvW": null, "loadW": null, "socPct": 50.0})
    }
    fn feed_in_blocked(&self) -> bool {
        self.t() >= self.feed_in_ab
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
    async fn read(&self, _fc: u8, a: u32, _c: u32, _u: Option<u16>) -> JsResult<Vec<u16>> {
        Ok(self.xfer(|| if a == 30051 { vec![0, 8007, 0, 9358] } else { vec![0, 2507, 0, 600] }).await)
    }
    async fn gate_submit(&self, op: Value, _h: bool) -> JsResult<Value> {
        let a = &op["legacy"]["args"][0];
        let v = i64::from(((a["values"][0].as_u64().unwrap() << 16) | a["values"][1].as_u64().unwrap()) as u32 as i32);
        let addr = a["address"].as_u64().unwrap();
        self.xfer(|| {
            let t = self.t();
            let mut w = self.w.lock().unwrap();
            if addr == 40149 {
                w.wspt = v as f64;
                w.last_wspt_at = t;
            } else {
                w.on = v == 802;
            }
            w.writes.push((t, addr, v));
        })
        .await;
        Ok(json!({"outcome": "ok", "result": null, "delivery": "acked"}))
    }
}

/// Lauf über `secs` (`opts`: Zusatzangaben des Sollwerts; nur für den Nachbau `gain`, `feedInAb` und `noGridChargeAb` in
/// s); liefert je Sekunde (t, Netz, Akku) nach der ersten Freigabe und den größten Abstand der Sollwerte.
async fn lauf(
    resp: f64,
    feed_in_blocked: bool,
    net: Net,
    secs: u64,
    sp: impl Fn(f64) -> f64,
    opts: Value,
) -> (Arc<Env>, Vec<(f64, f64, f64)>, f64) {
    let e = Arc::new(Env {
        start: Instant::now(),
        resp,
        net,
        w: Mutex::new(W { on: false, wspt: 0.0, last_wspt_at: 0.0, grid: None, bat: None, writes: vec![] }),
        bus: tokio::sync::Mutex::new(None),
        feed_in_ab: opts["feedInAb"].as_f64().unwrap_or(if feed_in_blocked { 0.0 } else { f64::INFINITY }),
        gain: opts["gain"].as_f64(),
    });
    let ngc_ab = opts["noGridChargeAb"].as_f64().unwrap_or(if opts["noGridCharge"] == true { 0.0 } else { f64::INFINITY });
    let h = Arc::new(BatteryActuatorHost::new(e.clone() as Arc<dyn HostEnv>));
    let e2 = e.clone();
    let poll = tokio::spawn(async move {
        loop {
            e2.poll().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let h2 = h.clone();
    let tick = tokio::spawn(async move {
        loop {
            h2.tick_all().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let (mut tr, mut gap) = (vec![], 0f64);
    for i in 0..secs {
        if i % 15 == 0 {
            h.apply_setpoint_raw("sma-speedwire", "gridSetpointW", sp(e.t()), "eos", &json!({"noGridCharge": e.t() >= ngc_ab})).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let on = e.w.lock().unwrap().on;
        if on {
            tr.push((e.t(), e.grid(), e.bat()));
            let l = e.w.lock().unwrap().last_wspt_at;
            gap = gap.max(e.t() - l);
        }
    }
    poll.abort();
    tick.abort();
    (e, tr, gap)
}

/// Die Grenzwert-Tests beweisen nur etwas, wenn DVhub wirklich führt und den Akku bewegt; ohne Aufzeichnung bestünde jede Grenze.
fn gefuehrt(name: &str, tr: &[(f64, f64, f64)], secs: usize) {
    let akku = tr.iter().map(|x| x.2.abs()).fold(0.0, f64::max);
    assert!(tr.len() * 10 >= secs * 9 && akku >= 1000.0, "{name}: DVhub führte {} von {secs} s, Akku höchstens {akku:.0} W", tr.len());
}

fn zeig(name: &str, e: &Env, tr: &[(f64, f64, f64)], gap: f64) {
    let w: Vec<String> = e.w.lock().unwrap().writes.iter().take(22).map(|w| format!("{:.0}s:{}={}", w.0, w.1 % 100, w.2)).collect();
    let imp: f64 = tr.iter().map(|x| x.1.max(0.0)).sum::<f64>() / 3600.0;
    let exp: f64 = tr.iter().map(|x| (-x.1).max(0.0)).sum::<f64>() / 3600.0;
    let mx = tr.iter().map(|x| x.1).fold(f64::MIN, f64::max);
    let mn = tr.iter().map(|x| x.1).fold(f64::MAX, f64::min);
    println!(
        "== {name}: Netz max {mx:.0} min {mn:.0} W, Bezug {imp:.0} Wh, Einspeisung {exp:.0} Wh, Sollwert-Abstand max {gap:.0} s\n   {w:?}"
    );
}

/// Netzladen verboten, gleichmäßig 2 kW Überschuss: der Akku darf nie mehr als den Überschuss laden.
#[tokio::test(start_paused = true)]
async fn netzladen_verboten_konstanter_ueberschuss() {
    let mut schlecht = vec![];
    for resp in [0.1, 5.0] {
        let (e, tr, gap) = lauf(resp, false, Box::new(|_| -2000.0), 3600, |_| 3000.0, json!({"noGridCharge": true})).await;
        gefuehrt("netzladen_verboten_konstanter_ueberschuss", &tr, 3600);
        zeig(&format!("PV-Laden, Antwort {resp} s"), &e, &tr, gap);
        let m = tr.iter().map(|x| x.1).fold(f64::MIN, f64::max);
        if m > 300.0 {
            schlecht.push((resp, m));
        }
    }
    assert!(schlecht.is_empty(), "Netzbezug trotz Verbot (Antwortzeit s, W): {schlecht:?}");
}

/// Fester Netz-Sollwert bei fester Last: der Regelkreis muss einschwingen.
#[tokio::test(start_paused = true)]
async fn regelkreis_schwingt_ein() {
    let mut schlecht = vec![];
    for resp in [0.1, 5.0] {
        for sp in [3000.0, -2000.0] {
            let (e, tr, gap) = lauf(resp, false, Box::new(|_| 1000.0), 3600, move |_| sp, json!({})).await;
            gefuehrt("regelkreis_schwingt_ein", &tr, 3600);
            zeig(&format!("Sollwert {sp}, Antwort {resp} s"), &e, &tr, gap);
            let late: Vec<f64> = tr.iter().filter(|x| x.0 > 1200.0).map(|x| (x.1 - sp).abs()).collect();
            let m = late.iter().copied().fold(0.0, f64::max);
            let over = tr.iter().map(|x| (x.1 - sp) * sp.signum()).fold(f64::MIN, f64::max);
            if m > 500.0 || over > 500.0 {
                schlecht.push((resp, sp, m, over));
            }
        }
    }
    assert!(schlecht.is_empty(), "(Antwort, Sollwert, Abweichung nach 20 min, größte Überschreitung): {schlecht:?}");
}

/// Einspeisung aus dem Akku gesperrt, konstante Restlast 1500 W.
#[tokio::test(start_paused = true)]
async fn einspeisung_gesperrt_konstante_last() {
    let mut schlecht = vec![];
    for resp in [0.1, 5.0] {
        let (e, tr, gap) = lauf(resp, true, Box::new(|_| 1500.0), 3600, |_| -3000.0, json!({})).await;
        gefuehrt("einspeisung_gesperrt_konstante_last", &tr, 3600);
        zeig(&format!("nur Last decken, Antwort {resp} s"), &e, &tr, gap);
        let m = tr.iter().map(|x| x.1).fold(f64::MAX, f64::min);
        if m < -300.0 {
            schlecht.push((resp, m));
        }
    }
    assert!(schlecht.is_empty(), "Einspeisung aus dem Akku trotz Sperre: {schlecht:?}");
}

/// Netzladen verboten, 2 kW Überschuss; der Plan wechselt zwischen Entladen und PV-Laden. Netz und Akku werden 20–30 s
/// auseinander gemessen: `Netz − Akku` mischt vorher und nachher.
#[tokio::test(start_paused = true)]
async fn netzladen_verboten_nach_sollwertwechsel() {
    let mut schlecht = vec![];
    for off in 0..12 {
        let o = f64::from(off) * 5.0;
        let sp = move |t: f64| if ((t + o) / 900.0) as i64 % 2 == 0 { -5000.0 } else { 3000.0 };
        let (e, tr, gap) = lauf(0.1, false, Box::new(|_| -2000.0), 5400, sp, json!({"noGridCharge": true})).await;
        gefuehrt("netzladen_verboten_nach_sollwertwechsel", &tr, 5400);
        let m = tr.iter().map(|x| x.1).fold(f64::MIN, f64::max);
        let s = tr.iter().filter(|x| x.1 > 100.0).count();
        if m > 300.0 {
            zeig(&format!("Wechsel, Versatz {o} s"), &e, &tr, gap);
            schlecht.push((o, m, s));
        }
    }
    assert!(schlecht.is_empty(), "Netzbezug beim PV-Laden trotz Verbot (Versatz s, W, Sekunden): {schlecht:?}");
}

/// Umgekehrt: Einspeisung aus dem Akku gesperrt, Restlast 1500 W; der Plan wechselt zwischen Netzladen und Entladen.
#[tokio::test(start_paused = true)]
async fn einspeisung_gesperrt_nach_sollwertwechsel() {
    let mut schlecht = vec![];
    for resp in [0.1, 5.0] {
        for off in 0..12 {
            let o = f64::from(off) * 5.0;
            let sp = move |t: f64| if ((t + o) / 900.0) as i64 % 2 == 0 { 5000.0 } else { -3000.0 };
            let (e, tr, gap) = lauf(resp, true, Box::new(|_| 1500.0), 5400, sp, json!({})).await;
            gefuehrt("einspeisung_gesperrt_nach_sollwertwechsel", &tr, 5400);
            let m = tr.iter().map(|x| x.1).fold(f64::MAX, f64::min);
            if m < -300.0 {
                zeig(&format!("Entladen nach Netzladen, Antwort {resp} s, Versatz {o} s"), &e, &tr, gap);
                schlecht.push((resp, o, m, tr.iter().filter(|x| x.1 < -100.0).count()));
            }
        }
    }
    assert!(schlecht.is_empty(), "Einspeisung aus dem Akku trotz Sperre (Antwort, Versatz, W, Sekunden): {schlecht:?}");
}

/// Dasselbe wie `netzladen_verboten_nach_sollwertwechsel` bei langsamer Antwort; dazu: das PV-Laden kommt überhaupt zustande.
#[tokio::test(start_paused = true)]
async fn pv_laden_nach_sollwertwechsel_laedt_den_ueberschuss() {
    for resp in [0.1, 5.0] {
        let sp = |t: f64| if t < 900.0 { -5000.0 } else { 3000.0 };
        let (e, tr, gap) = lauf(resp, false, Box::new(|_| -2000.0), 2700, sp, json!({"noGridCharge": true})).await;
        zeig(&format!("PV-Laden nach Entladen, Antwort {resp} s"), &e, &tr, gap);
        let m = tr.iter().map(|x| x.1).fold(f64::MIN, f64::max);
        assert!(m <= 300.0, "Netzbezug {m} W trotz Verbot (Antwort {resp} s)");
        let bat = tr.last().unwrap().2;
        assert!((1800.0..=2000.0).contains(&bat), "Antwort {resp} s: am Ende lädt der Akku {bat} W statt 2000 W");
    }
}

/// Schlimmste Zeiten (s) über 40 Versätze zum Bus: bis zur ersten Wirkung und bis die Grenze auf 300 W eingehalten ist;
/// dazu das Netz (min, max) danach. `lauf_ab(ab)` liefert den Verlauf, `ueber` die Überschreitung einer Zeile in W.
async fn schlimmste<F: Future<Output = Vec<(f64, f64, f64)>>>(
    lauf_ab: impl Fn(f64) -> F,
    ueber: impl Fn(&(f64, f64, f64)) -> f64,
) -> (f64, f64, f64, f64) {
    let (mut erste, mut ganz, mut mn, mut mx) = (0f64, 0f64, f64::MAX, f64::MIN);
    for off in 0..40 {
        let ab = 1500.0 + f64::from(off) * 5.0;
        let tr: Vec<_> = lauf_ab(ab).await.into_iter().filter(|x| x.0 > ab + 1.0).collect();
        let vorher = ueber(&tr[0]);
        let bis = |w: f64| tr.iter().filter(|x| ueber(x) > w).map(|x| x.0 - ab).fold(0.0, f64::max);
        (erste, ganz) = (erste.max(bis(vorher - 100.0)), ganz.max(bis(300.0)));
        for x in tr.iter().filter(|x| x.0 > ab + 900.0) {
            (mn, mx) = (mn.min(x.1), mx.max(x.1));
        }
    }
    (erste, ganz, mn, mx)
}

/// Eine engere Grenze wirkt mit dem nächsten Write voll, in beide Richtungen und auch als Verbot. Hält die Zahlen in
/// docs/SMA.md fest.
#[tokio::test(start_paused = true)]
async fn engere_grenze_wirkt_mit_dem_naechsten_write_voll() {
    let mut schlecht = vec![];
    for (resp, max) in [(0.1, 90.0), (5.0, 180.0)] {
        let mut pruefe = |name: &str, (erste, ganz, mn, mx): (f64, f64, f64, f64), soll: f64| {
            println!("{name}, Antwort {resp} s: erste Wirkung {erste:.0} s, eingehalten nach {ganz:.0} s, danach Netz {mn:.0}..{mx:.0} W");
            if ganz > max || (mn - soll).abs() > 200.0 || (mx - soll).abs() > 200.0 {
                schlecht.push((name.to_string(), resp, erste, ganz, mn, mx));
            }
        };
        let r = |net: f64, sp: [f64; 2], o: &'static str| {
            move |ab: f64| async move {
                let sp = move |t: f64| if t < ab { sp[0] } else { sp[1] };
                lauf(resp, false, Box::new(move |_| net), 3000, sp, if o.is_empty() { json!({}) } else { json!({ o: ab }) }).await.1
            }
        };
        pruefe("Bezug 5000 -> 1000 W", schlimmste(r(1000.0, [5000.0, 1000.0], ""), |x| x.1 - 1000.0).await, 1000.0);
        pruefe("Einspeisung 5000 -> 1000 W", schlimmste(r(1000.0, [-4000.0, -1000.0], ""), |x| -x.1 - 1000.0).await, -1000.0);
        pruefe("Netzladen verboten", schlimmste(r(-1000.0, [3000.0, 3000.0], "noGridChargeAb"), |x| x.1).await, 0.0);
        pruefe("Einspeisung gesperrt", schlimmste(r(1000.0, [-3000.0, -3000.0], "feedInAb"), |x| -x.1).await, 0.0);
    }
    assert!(schlecht.is_empty(), "{schlecht:#?}");
}

/// Die Hauslast steigt während der Dimmung (Grenze 3000 W, Last 1000 → 2500 W), kurz nach der Dimmung oder viel später.
/// DVhub sieht das erst mit der nächsten Messung, dann reicht ein Schritt; steht die Dimmung noch aus, kommt sie davor.
#[tokio::test(start_paused = true)]
async fn hauslast_steigt_waehrend_der_dimmung() {
    let mut schlecht = vec![];
    for (resp, max) in [(0.1, 220.0), (5.0, 345.0)] {
        for nach in [5.0, 60.0, 120.0, 900.0] {
            let schritte = std::cell::Cell::new(0usize);
            let schritte_max = &schritte;
            let l = |ab: f64| async move {
                let net = move |t: f64| if t < ab { 1000.0 } else { 2500.0 };
                let sp = move |t: f64| if t < ab - nach { 5000.0 } else { 3000.0 };
                let (e, tr, _) = lauf(resp, false, Box::new(net), 3000, sp, json!({})).await;
                let mut w: Vec<_> = e.w.lock().unwrap().writes.iter().filter(|w| w.0 > ab && w.1 == 40149).map(|w| w.2).collect();
                w.dedup();
                schritte_max.set(schritte_max.get().max(w.len()));
                tr
            };
            let (_, ganz, mn, mx) = schlimmste(l, |x| x.1 - 3000.0).await;
            println!(
                "Last steigt {nach} s nach der Dimmung, Antwort {resp} s: eingehalten nach {ganz:.0} s, danach Netz {mn:.0}..{mx:.0} W"
            );
            // `w` beginnt mit dem Sollwert beim Lastsprung (Auffrischen); danach die Dimmung (falls noch offen) und ein Schritt.
            let n = schritte.get();
            if ganz > max || mx > 3200.0 || mn < 2800.0 || n > 3 {
                schlecht.push((resp, nach, ganz, mn, mx, n));
            }
        }
    }
    assert!(schlecht.is_empty(), "(Antwort, s nach Dimmung, eingehalten nach, Netz min, max, Sollwerte): {schlecht:?}");
}

/// Lockern bleibt gedämpft: der erste Schritt nimmt höchstens 70 % der Abweichung.
#[tokio::test(start_paused = true)]
async fn lockern_bleibt_gedaempft() {
    let sp = |t: f64| if t < 1500.0 { 1000.0 } else { 5000.0 };
    let (e, _, _) = lauf(0.1, false, Box::new(|_| 1000.0), 3000, sp, json!({})).await;
    let w: Vec<i64> = e.w.lock().unwrap().writes.iter().filter(|w| w.0 > 1500.0 && w.1 == 40149 && w.2 != 0).map(|w| w.2).collect();
    assert_eq!(w[0], -2800, "{w:?}");
}

/// Messung, keine Prüfung: volle Schritte auch im Normalbetrieb? Springende Last (500/2500 W), Grenze 3000 W.
#[tokio::test(start_paused = true)]
#[ignore = "Messung für docs/SMA.md, von Hand"]
async fn messung_schrittweite_bei_springender_last() {
    for resp in [0.1, 5.0] {
        for sp in [3000.0, -2000.0] {
            for periode in [40.0, 90.0, 150.0, 300.0, 600.0, 1200.0] {
                for gain in [0.7, 1.0] {
                    let (mut wh, mut mx, mut n) = (0f64, 0f64, 0f64);
                    for off in 0..10 {
                        let o = f64::from(off) * periode / 10.0;
                        let net = move |t: f64| if ((t + o) / periode) as i64 % 2 == 0 { 500.0 } else { 2500.0 };
                        let (_, tr, _) = lauf(resp, false, Box::new(net), 7200, move |_| sp, json!({"gain": gain})).await;
                        for x in tr.iter().filter(|x| x.0 > 600.0) {
                            let u = ((x.1 - sp) * f64::signum(sp)).max(0.0);
                            (wh, mx, n) = (wh + u / 3600.0, mx.max(u), n + 1.0);
                        }
                    }
                    println!(
                        "Antwort {resp} s, Sollwert {sp}, Last springt alle {periode} s, Schritt {gain}: über der Grenze max {mx:.0} W, {:.0} Wh je Stunde",
                        wh * 3600.0 / n
                    );
                }
            }
        }
    }
}

/// Der Sollwert wandert dauernd (Regler von außen): Jeder Write macht das Messpaar ungültig. Trotzdem muss regelmäßig ein
/// neues zustande kommen: keine 0-W-Zeiten, und ein Lastsprung um 3 kW bei t = 1800 s hält die Grenze bald wieder ein.
#[tokio::test(start_paused = true)]
async fn wandernder_sollwert() {
    let mut schlecht = vec![];
    for resp in [0.1, 5.0] {
        // Schritt in W (drei Stufen unter 3000 W; bei 1000 W ist die unterste Stufe genau die Last, 0 W also richtig); negativ: Einspeisung, Last fällt um 3 kW.
        for (schritt, basis) in [(400.0, 3000.0), (1000.0, 3000.0), (400.0, -3000.0)] {
            for p in [15.0, 30.0, 60.0, 120.0] {
                let v: f64 = f64::signum(basis);
                let net = move |t: f64| if t > 1800.0 { v * 4000.0 } else { v * 1000.0 };
                let sp = move |t: f64| basis - v * schritt * ((t / p) as i64 % 3) as f64;
                let (_, tr, _) = lauf(resp, false, Box::new(net), 5400, sp, json!({})).await;
                let null = tr.iter().filter(|x| x.0 > 600.0 && x.2.abs() < 1.0).count();
                let spaet: Vec<f64> = tr.iter().filter(|x| x.0 > 2200.0).map(|x| x.1 * v).collect();
                let ueber = spaet.iter().filter(|x| **x > 3300.0).count();
                let mx = spaet.iter().copied().fold(0.0, f64::max);
                println!(
                    "Sollwert {basis} wandert alle {p} s um {schritt} W, Antwort {resp} s: {null} s auf 0 W, {ueber} s über der Grenze ab 400 s nach dem Lastsprung (max {mx:.0} W)"
                );
                if ueber > 60 || (schritt < 500.0 && null > 0) {
                    schlecht.push((resp, basis, schritt, p, null, ueber, mx));
                }
            }
        }
    }
    assert!(schlecht.is_empty(), "(Antwort, Sollwert, Schritt, Periode, s auf 0 W, s darüber, max W): {schlecht:#?}");
}
