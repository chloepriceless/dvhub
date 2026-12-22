//! §14a mit wechselnder PV und Vorgabe (Simulation der Gegenprüfung mit festen Grenzen): Fällt die Sonne weg, sinkt das Budget sofort;
//! es steigt selten. Zeilen `K1`/`M1`/`K` mit `-- --nocapture`.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]
use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, CtrlView, MqttHandler, MqttHubPort, PortError, PortResult, WallboxPort, WallboxStatus};
use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::p14a_dienst::P14aRuntime;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T: i64 = 1_796_727_600_000;

type Direkt = Arc<Mutex<(f64, Option<f64>)>>;
/// Von DVhub gesenkter Höchststrom des Ladepunkts: `Some(vorher)`.
type Gesenkt = Arc<Mutex<Option<Option<f64>>>>;
struct Wb(Arc<Mutex<Value>>, Direkt, Gesenkt);
#[async_trait]
impl WallboxPort for Wb {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _i: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        self.1.lock().unwrap().1
    }
    fn evcc_max_before(&self, _lp: i64) -> Option<Option<f64>> {
        *self.2.lock().unwrap()
    }
    fn status_json(&self) -> Value {
        json!({"evcc": *self.0.lock().unwrap(), "charger": {"powerW": self.1.lock().unwrap().0, "connected": true}})
    }
}
struct Ctrl(Value);
impl CtrlView for Ctrl {
    fn get(&self, k: &str) -> Option<Value> {
        self.0.get(k).cloned()
    }
}
struct Hub(Mutex<bool>);
#[async_trait]
impl MqttHubPort for Hub {
    fn connected(&self) -> bool {
        *self.0.lock().unwrap()
    }
    fn subscribe(&self, p: &str, h: MqttHandler) -> u64 {
        h(p, b"1", true);
        1
    }
}

struct Rig {
    ctx: Ctx,
    clock: FakeClock,
    evcc: Arc<Mutex<Value>>,
    rt: Arc<P14aRuntime>,
    direkt: Direkt,
    gesenkt: Gesenkt,
    meter: dvhub_core::SliceWriter,
}

fn lp(id: i64, w: f64) -> Value {
    json!({"id": id, "title": format!("Box {id}"), "chargePowerW": w, "charging": w > 0.0, "connected": true, "phasesConfigured": 3})
}

/// EOS-Steuerung aus; `limit` = Grenze der Steuerbox.
fn rig(name: &str, limit: Option<f64>, p14a: Value, wallbox: Value, lps: Vec<Value>) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("p14a-pv-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    let mut p = json!({"enabled": true, "source": "eebus", "autoDevices": true, "batteryAssist": false});
    p.as_object_mut().unwrap().extend(p14a.as_object().unwrap().clone());
    c.raw_config = json!({"gridPositiveMeans": "grid_import", "paragraph14a": p, "wallbox": wallbox,
        "evcc": {"url": "http://127.0.0.1:7070"},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evPhases": 3}});
    c.effective_config = c.raw_config.clone();
    let clock = FakeClock::new(T);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"batteryPowerW": 0}));
    let meter = ctx.state.writer(Slice::Meter).unwrap();
    meter.set(json!({"ok": true, "updatedAt": T, "grid_total_w": 11500}));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": limit}))));
    let direkt: Direkt = Arc::new(Mutex::new((11_000.0, None)));
    let gesenkt = Gesenkt::default();
    let evcc = Arc::new(Mutex::new(json!({"url": "http://127.0.0.1:7070", "lastPolledAt": T, "lastError": null, "loadpoints": lps})));
    ctx.ports.wallbox.install(Arc::new(Wb(evcc.clone(), direkt.clone(), gesenkt.clone())));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).unwrap().p14a);
    rt.update(&ctx);
    Rig { ctx, clock, evcc, rt, direkt, gesenkt, meter }
}

fn codes(s: &Value) -> Vec<&str> {
    s["issues"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str()).collect()
}

/// Ampere, die eine dreiphasige Box unter `cap` lädt (unter 6 A: aus).
fn amp(cap: Option<f64>) -> f64 {
    let a = cap.map_or(16.0, |c| (c / 690.0).floor().min(16.0));
    if a < 6.0 { 0.0 } else { a }
}

/// Fünf Minuten: Die Box folgt den Grenzen (`box_` rechnet sie in Ampere um), Zähler = Box + 500 W Haus. Ergebnis: kleinste und
/// größte Leistung der Box in der zweiten Hälfte.
fn simuliere(r: &Rig, lps: impl Fn(f64) -> Vec<Value>, box_: impl Fn(&Rig) -> f64) -> (f64, f64) {
    let mut verlauf = vec![];
    let mut p = 11_000.0;
    for k in 1..=60 {
        r.clock.advance(5_000);
        let now = T + k * 5_000;
        r.meter.set(json!({"ok": true, "updatedAt": now, "grid_total_w": p + 500.0}));
        *r.evcc.lock().unwrap() =
            json!({"url": r.evcc.lock().unwrap()["url"].clone(), "lastPolledAt": now, "lastError": null, "loadpoints": lps(p)});
        r.rt.update(&r.ctx);
        let a = box_(r);
        p = a * 690.0;
        *r.direkt.lock().unwrap() = (p, Some(amp(r.rt.wallbox_cap_w()) * 690.0));
        verlauf.push(p);
    }
    let ende = &verlauf[30..];
    (ende.iter().copied().fold(f64::MAX, f64::min), ende.iter().copied().fold(0.0, f64::max))
}

fn goe() -> Value {
    json!({"type": "goe", "goe": {"url": "http://127.0.0.1:1"}})
}
fn evcc_cap(r: &Rig, id: i64) -> Option<f64> {
    r.ctx.ports.p14a_view.get().evcc_cap_w(&format!("wallbox:evcc:{id}"))
}
/// Ladepunkt mit Höchststrom und Phasen aus evcc.
fn lp_a(id: i64, w: f64, phasen: i64, ampere: i64) -> Value {
    let mut l = lp(id, w);
    l["phasesConfigured"] = json!(phasen);
    l["maxCurrentA"] = json!(ampere);
    l
}
/// (n, Mindestleistung, Grenze)
fn zahlen(r: &Rig) -> (Value, Value, Value) {
    let s = r.rt.summary(&r.ctx);
    (s["n"].clone(), s["pminW"].clone(), s["limitW"].clone())
}

struct Eeb;
#[async_trait]
impl dvhub_core::ports::EebusPort for Eeb {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        Default::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        vec![]
    }
    async fn set_device_limit(&self, _s: &str, _w: Option<f64>) -> PortResult<()> {
        Ok(())
    }
    fn consumption_devices(&self) -> Vec<Value> {
        vec![
            json!({"id": "eebus:abc", "ski": "abc", "name": "Box", "kind": "ladepunkt", "maxW": 11000, "powerW": 11000, "startW": 4140, "available": true}),
        ]
    }
}

/// Angabe des Kunden zum ersten Paar speichern (`None` = zurücknehmen).
fn angabe(r: &Rig, same: Option<bool>) {
    let pair = r.rt.summary(&r.ctx)["pairs"][0]["pair"].clone();
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["paragraph14a"]["wallboxPairs"] = same.map_or(json!([]), |s| json!([{"pair": pair, "same": s}]));
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
}

/// Box: direkt?, Ladepunkt (0 = keiner), Phasen, Wunsch je Takt (laden?).
#[derive(Clone, Debug)]
struct B {
    d: bool,
    lp: i64,
    ph: f64,
    an: Vec<(i64, i64)>,
}
impl B {
    fn will(&self, k: i64) -> f64 {
        if self.an.iter().any(|(a, b)| k >= *a && k < *b) { if self.ph == 1.0 { 32.0 } else { 16.0 } } else { 0.0 }
    }
}
/// Szenario: Vorgabe und PV als Stufen (ab Takt, Wert); Antworten (Takt, Ladepunkt, dieselbe?).
#[derive(Clone, Debug)]
struct S {
    limit: Vec<(i64, Option<f64>)>,
    pv: Vec<(i64, f64)>,
    haus: f64,
    takte: i64,
    sz: usize,
    ec: usize,
    em: usize,
    antw: Vec<(i64, i64, Option<bool>)>,
    neu: i64,
    dm: bool,
}
fn std_s() -> S {
    S { limit: vec![(20, Some(4200.0))], pv: vec![], haus: 500.0, takte: 480, sz: 2, ec: 3, em: 3, antw: vec![], neu: -1, dm: true }
}
#[derive(Debug, Default)]
struct R {
    max_ueber: f64,
    lang: i64,
    summe: i64,
    wann: i64,
    starts: Vec<i64>,
    stopps: Vec<i64>,
    ende: Vec<f64>,
    verlauf: Vec<Vec<f64>>,
    cap: Vec<(Option<f64>, Option<f64>)>,
    max_starts_je_dimmung: i64,
    max_stopps_je_dimmung: i64,
}

fn stufe<T: Copy>(v: &[(i64, T)], k: i64, sonst: T) -> T {
    v.iter().rev().find(|(a, _)| k >= *a).map_or(sonst, |x| x.1)
}

fn welt3(r: &Rig, bx: &[B], s: &S) -> R {
    let n_lp = bx.iter().map(|b| b.lp).max().unwrap_or(0);
    let nb = bx.len();
    let mut out = R { starts: vec![0; nb], stopps: vec![0; nb], ende: vec![0.0; nb], ..R::default() };
    let mut p: Vec<f64> = bx.iter().map(|b| b.will(0) * 230.0 * b.ph).collect();
    let (mut ph, mut hist): (Vec<Vec<f64>>, Vec<(Option<f64>, Vec<Option<f64>>)>) = (vec![], vec![]);
    let mut rt = r.rt.clone();
    let (mut alt_l, mut schon, mut ueber) = (None, 0i64, 0);
    let (mut st, mut sp) = (vec![0i64; nb], vec![0i64; nb]);
    for k in 1..=s.takte {
        r.clock.advance(5_000);
        let now = {
            use dvhub_types::Clock;
            r.clock.now_ms()
        };
        let (l, pv) = (stufe(&s.limit, k, None), stufe(&s.pv, k, 0.0));
        ph.push(p.clone());
        r.meter.set(json!({"ok": true, "updatedAt": now, "grid_total_w": p.iter().sum::<f64>() + s.haus - pv}));
        if k % 3 == 1 {
            let alt = &ph[ph.len().saturating_sub(1 + s.em)];
            let mut ev = r.evcc.lock().unwrap();
            ev["lastPolledAt"] = json!(now);
            ev["loadpoints"] = (1..=n_lp)
                .map(|i| {
                    let w: f64 = bx.iter().zip(alt).filter(|(b, _)| b.lp == i).map(|(_, w)| *w).sum();
                    let pz = bx.iter().find(|b| b.lp == i).map_or(3.0, |b| b.ph);
                    let mut x = lp(i, w);
                    x["phasesConfigured"] = json!(pz);
                    x["maxCurrentA"] = json!(if pz == 1.0 { 32 } else { 16 });
                    x
                })
                .collect();
        }
        r.direkt.lock().unwrap().0 = if s.dm { bx.iter().zip(&p).filter(|(b, _)| b.d).map(|(_, w)| *w).sum() } else { f64::NAN };
        if l != alt_l || k == 1 {
            r.ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": l}))));
        }
        if l.is_some() && alt_l.is_none() {
            st.fill(0);
            sp.fill(0);
        }
        if l != alt_l {
            schon = k + 1 + (s.sz + s.ec) as i64;
        }
        alt_l = l;
        for (_, lpn, same) in s.antw.iter().filter(|a| a.0 == k) {
            let mut c = (*r.ctx.config.current()).clone();
            let key = format!("goe|127.0.0.1|evcc:{lpn}|Box {lpn}");
            let mut a: Vec<Value> = c.raw_config["paragraph14a"]["wallboxPairs"].as_array().cloned().unwrap_or_default();
            a.retain(|x| x["pair"] != json!(key));
            a.extend(same.map(|x| json!({"pair": key, "same": x})));
            c.raw_config["paragraph14a"]["wallboxPairs"] = json!(a);
            c.effective_config = c.raw_config.clone();
            r.ctx.config.publish(c);
        }
        if k == s.neu {
            rt = P14aRuntime::new(&r.ctx);
        }
        rt.update(&r.ctx);
        let d = rt.wallbox_cap_w();
        hist.push((d, (1..=n_lp).map(|i| rt.evcc_cap_w(&format!("wallbox:evcc:{i}"))).collect()));
        out.cap.push((d, hist.last().unwrap().1.first().copied().flatten()));
        r.direkt.lock().unwrap().1 = Some(d.unwrap_or(11040.0));
        let bei = |t: usize| &hist[hist.len().saturating_sub(1 + t)];
        for (i, b) in bx.iter().enumerate() {
            let f = |c: Option<f64>| {
                c.map_or(32.0, |c| {
                    let a = (c / 230.0 / b.ph).floor();
                    if a < 6.0 { 0.0 } else { a }
                })
            };
            let mut a = b.will(k);
            if b.d {
                a = a.min(f(bei(s.sz).0));
            }
            if b.lp > 0 {
                a = a.min(f(bei(s.sz + s.ec).1[(b.lp - 1) as usize]));
            }
            let neu = a * 230.0 * b.ph;
            if l.is_some() && b.will(k) > 0.0 && b.will(k - 1) > 0.0 {
                if neu > 0.0 && p[i] == 0.0 {
                    st[i] += 1;
                    out.starts[i] += 1;
                }
                if neu == 0.0 && p[i] > 0.0 {
                    sp[i] += 1;
                    out.stopps[i] += 1;
                }
            }
            p[i] = neu;
            if k > s.takte - 24 {
                out.ende[i] += neu / 24.0;
            }
        }
        out.max_starts_je_dimmung = out.max_starts_je_dimmung.max(*st.iter().max().unwrap());
        out.max_stopps_je_dimmung = out.max_stopps_je_dimmung.max(*sp.iter().max().unwrap());
        let darf = l.map(|l| l + (pv - s.haus).max(0.0));
        let sum: f64 = p.iter().sum();
        let zu = darf.is_some_and(|d| sum > d + 1.0) && k > schon;
        ueber = if zu { ueber + 5 } else { 0 };
        if zu {
            out.summe += 5;
            out.max_ueber = out.max_ueber.max(sum - darf.unwrap());
        }
        if ueber > out.lang {
            out.lang = ueber;
            out.wann = k;
        }
        out.verlauf.push(p.clone());
    }
    out
}
fn r3(name: &str, extra: Value, wb: Value) -> Rig {
    rig(name, None, extra, wb, vec![])
}
fn kurz(n: &str, r: &R) {
    println!(
        "K {n} | drüber {} s am Stück, {} s gesamt, +{:.0} W | Starts {:?} Stopps {:?} | Ende {:?}",
        r.lang,
        r.summe,
        r.max_ueber,
        r.starts,
        r.stopps,
        r.ende.iter().map(|x| x.round()).collect::<Vec<_>>()
    );
}

struct Zuf(u64);
impl Zuf {
    fn n(&mut self, m: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % m
    }
    fn w<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.n(v.len() as u64) as usize]
    }
}

/// So lange darf die Summe darüber liegen: 35 s, mit langsamer Box oder langsamem evcc deren Zeit und zwei Takte.
fn erlaubt(s: &S) -> i64 {
    (5 * (s.sz + s.ec + 2) as i64).max(35)
}

/// Zufällige Szenarien, fester Startwert. Antwort: keine oder richtig (von Anfang an).
#[tokio::test]
async fn zufall() {
    let mut z = Zuf(4711);
    let n: u64 = std::env::var("PV_LAEUFE").ok().and_then(|x| x.parse().ok()).unwrap_or(500);
    let mut stat: std::collections::BTreeMap<String, (i64, i64, i64, i64, i64, i64, i64)> = Default::default();
    let mut schlimm: Vec<(i64, String)> = vec![];
    let mut viel: Vec<(i64, String)> = vec![];
    for i in 0..n {
        let an = |z: &mut Zuf| {
            let a = z.w(&[0, 0, 15, 40, 60, 62, 120]);
            let e = a + z.w(&[60, 150, 1000, 1000]) as i64;
            vec![(a, e), (e + 40, 2000)]
        };
        let ph = |z: &mut Zuf| z.w(&[3.0, 3.0, 1.0]);
        let form = z.n(5);
        let bx: Vec<B> = match form {
            0 => vec![B { d: true, lp: 1, ph: ph(&mut z), an: an(&mut z) }],
            1 => vec![B { d: true, lp: 0, ph: ph(&mut z), an: an(&mut z) }, B { d: false, lp: 1, ph: ph(&mut z), an: an(&mut z) }],
            2 => vec![B { d: true, lp: 2, ph: ph(&mut z), an: an(&mut z) }, B { d: false, lp: 1, ph: ph(&mut z), an: an(&mut z) }],
            3 => vec![
                B { d: true, lp: 0, ph: ph(&mut z), an: an(&mut z) },
                B { d: false, lp: 1, ph: ph(&mut z), an: an(&mut z) },
                B { d: false, lp: 2, ph: ph(&mut z), an: an(&mut z) },
            ],
            _ => vec![B { d: false, lp: 1, ph: ph(&mut z), an: an(&mut z) }, B { d: false, lp: 2, ph: ph(&mut z), an: an(&mut z) }],
        };
        let wb = if form == 4 { json!({"type": "evcc"}) } else { goe() };
        let ls = [4200.0, 5000.0, 7560.0, 9000.0, 14000.0];
        let limit = match z.n(4) {
            0 => vec![(20, Some(z.w(&ls)))],
            1 => vec![(20, Some(z.w(&ls))), (160, Some(z.w(&ls))), (300, Some(z.w(&ls)))],
            2 => vec![(20, Some(z.w(&ls))), (140, None), (150, Some(z.w(&ls))), (260, None), (340, Some(z.w(&ls)))],
            _ => vec![(20, Some(z.w(&ls))), (200, None), (320, Some(z.w(&ls)))],
        };
        let pv = match z.n(3) {
            0 => vec![],
            1 => vec![(0, 8000.0), (z.w(&[70, 180, 250]), 0.0)],
            _ => (0..12).map(|j| (j * 40, z.w(&[0.0, 2000.0, 5000.0, 9000.0]))).collect(),
        };
        let richtig = z.n(2) == 0;
        let antw: Vec<(i64, i64, Option<bool>)> = if richtig && form != 4 {
            match form {
                0 => vec![(1, 1, Some(true))],
                1 => vec![(1, 1, Some(false))],
                2 => vec![(1, 1, Some(false)), (1, 2, Some(true))],
                _ => vec![(1, 1, Some(false)), (1, 2, Some(false))],
            }
        } else {
            vec![]
        };
        let s = S {
            limit,
            pv,
            haus: z.w(&[300.0, 1500.0, 3000.0]),
            takte: 480,
            sz: z.w(&[1, 2, 6]),
            ec: z.w(&[0, 3, 6]),
            em: z.w(&[0, 3, 6]),
            antw,
            neu: z.w(&[-1, -1, 60, 200]),
            dm: z.n(5) != 0,
        };
        // Form 4: Ladepunkt 1 ist die eigene Wallbox (Grenze kommt über den Port) -> als direkt gerechnet.
        let mut bx = bx;
        if form == 4 {
            bx[0].d = true;
        }
        let r = r3(&format!("k1-{i}"), if z.n(2) == 0 { json!({}) } else { json!({"allocation": "proportional"}) }, wb);
        let e = welt3(&r, &bx, &s);
        let name = format!(
            "{} {}",
            ["eine doppelt", "D und E1", "D=E2 und E1", "drei", "nur evcc zwei"][form as usize],
            if form == 4 {
                ""
            } else if richtig {
                "beantwortet"
            } else {
                "OFFEN"
            }
        );
        let x = stat.entry(name.clone()).or_default();
        x.0 += 1;
        x.1 = x.1.max(e.lang);
        x.2 += e.summe;
        x.3 += (e.lang > 35) as i64;
        x.4 = x.4.max(e.max_starts_je_dimmung);
        x.5 = x.5.max(e.max_stopps_je_dimmung);
        x.6 += (e.max_starts_je_dimmung > 1 || e.max_stopps_je_dimmung > 1) as i64;
        let t = format!(
            "#{i} {name} lang {} s bei Takt {} (+{:.0} W, gesamt {} s) Starts {:?}/{} Stopps {:?}/{} | {:?} | {:?}",
            e.lang,
            e.wann,
            e.max_ueber,
            e.summe,
            e.starts,
            e.max_starts_je_dimmung,
            e.stopps,
            e.max_stopps_je_dimmung,
            bx.iter().map(|b| (b.d, b.lp, b.ph, b.an.clone())).collect::<Vec<_>>(),
            s
        );
        assert!(e.lang <= erlaubt(&s), "{t}");
        // Eine Box: ruhig. Bei mehreren zählt die PV nicht; übrig bleibt die Verteilung nach Bedarf (wie in Node, auch ohne PV).
        assert!(e.max_starts_je_dimmung <= if form == 0 { 2 } else { 10 }, "{t}");
        schlimm.push((e.lang, t.clone()));
        viel.push((e.max_starts_je_dimmung.max(e.max_stopps_je_dimmung), t));
    }
    for (k, v) in &stat {
        println!(
            "K1 {k}: {} Läufe | längste {} s | gesamt {} s | Läufe >35 s: {} | max Starts/Stopps je Dimmung {}/{} | Läufe >1: {}",
            v.0, v.1, v.2, v.3, v.4, v.5, v.6
        );
    }
    schlimm.sort_by_key(|x| -x.0);
    viel.sort_by_key(|x| -x.0);
    for x in schlimm.iter().take(8) {
        println!("K1S {}", x.1);
    }
    for f in ["OFFEN", "beantwortet", "nur evcc"] {
        for x in viel.iter().filter(|x| x.1.contains(f)).take(3) {
            println!("K1V {}", x.1);
        }
    }
}

fn b(d: bool, lp: i64, an: Vec<(i64, i64)>) -> B {
    B { d, lp, ph: 3.0, an }
}
const IMMER: (i64, i64) = (0, 9999);

/// Lange Dimmung, Vorgabe lockert sich, PV kommt; Antwort im Lauf; falsche Antwort; Rücknahme.
#[tokio::test]
async fn ablaeufe() {
    let eine = || vec![b(true, 1, vec![IMMER])];
    let zwei = || vec![b(true, 0, vec![IMMER]), b(false, 1, vec![IMMER])];
    for (n, bx) in [("eine doppelt", eine()), ("zwei echte", zwei())] {
        for (m, s) in [
            ("4,2 dann 14 kW", S { limit: vec![(20, Some(4200.0)), (200, Some(14000.0))], ..std_s() }),
            ("14, 1 min 4,2, wieder 14 kW", S { limit: vec![(20, Some(14000.0)), (200, Some(4200.0)), (212, Some(14000.0))], ..std_s() }),
            ("4,2, PV 12 kW ab Minute 17", S { pv: vec![(200, 12000.0)], ..std_s() }),
            ("Antwort richtig bei Takt 200", S { antw: vec![(200, 1, Some(n == "eine doppelt"))], ..std_s() }),
            ("Antwort richtig, bei 300 zurück", S { antw: vec![(200, 1, Some(n == "eine doppelt")), (300, 1, None)], ..std_s() }),
            (
                "falsche Antwort, bei 300 berichtigt",
                S { antw: vec![(1, 1, Some(n != "eine doppelt")), (300, 1, Some(n == "eine doppelt"))], ..std_s() },
            ),
            ("9 kW, richtig bei 200", S { limit: vec![(20, Some(9000.0))], antw: vec![(200, 1, Some(n == "eine doppelt"))], ..std_s() }),
        ] {
            let r = r3(&format!("k2{n}{m}"), json!({}), goe());
            let e = welt3(&r, &bx, &s);
            // Eine falsche Antwort („dieselbe“ bei zwei Boxen) kann DVhub nicht erkennen: darüber bis zur Berichtigung.
            let falsch = n == "zwei echte" && m.starts_with("falsche Antwort");
            assert!(e.lang <= if falsch { 5 * 280 + 35 } else { 35 }, "{n} {m}: {} s", e.lang);
            assert!(e.max_starts_je_dimmung <= 2, "{n} {m}: {:?}", e.starts);
            if m == "4,2 dann 14 kW" {
                assert!(e.ende.iter().all(|w| *w >= 4140.0), "{n}: nach der Lockerung neu entschieden: {:?}", e.ende);
            }
            let bei: Vec<_> = [100, 195, 230, 290, 340, 470]
                .iter()
                .map(|k| (*k, e.verlauf[*k as usize].iter().map(|x| x.round()).collect::<Vec<_>>()))
                .collect();
            kurz(&format!("{n} | {m} | {bei:?}"), &e);
        }
    }
}

/// Kunde mit genau einer Box: nur evcc (ohne und mit EOS-Steuerung) oder nur direkt, mit PV: wie viel darf sie?
#[tokio::test]
async fn eine_box_ein_weg() {
    for (n, wb, eos, bx) in [
        ("nur evcc", json!({"type": "evcc"}), false, b(true, 1, vec![IMMER])),
        ("nur evcc mit EOS", json!({"type": "evcc"}), true, b(true, 1, vec![IMMER])),
        ("nur direkt", goe(), false, b(true, 0, vec![IMMER])),
    ] {
        for (m, pv) in [
            ("ohne PV", vec![]),
            ("PV 6,5 kW fest", vec![(0, 6500.0)]),
            ("PV kommt bei 200", vec![(200, 6500.0)]),
            ("PV wechselt je 60 s 4/7 kW", (0..60).map(|j| (j * 12, if j % 2 == 0 { 4000.0 } else { 7000.0 })).collect::<Vec<_>>()),
            ("PV wechselt je 5 min 0/7 kW", (0..20).map(|j| (j * 60, if j % 2 == 0 { 0.0 } else { 7000.0 })).collect()),
        ] {
            let r = r3(&format!("k3{n}{m}"), json!({}), wb.clone());
            if eos {
                let mut c = (*r.ctx.config.current()).clone();
                c.raw_config["optimizer"]["eosOptimizeEv"] = json!(true);
                c.raw_config["optimizer"]["evEvccControl"] = json!(true);
                c.effective_config = c.raw_config.clone();
                r.ctx.config.publish(c);
            }
            let mut bx = bx.clone();
            if n != "nur direkt" {
                bx.lp = 1;
            }
            let e = welt3(&r, &[bx], &S { pv, ..std_s() });
            let mittel = e.verlauf[60..].iter().map(|v| v[0]).sum::<f64>() / (e.verlauf.len() - 60) as f64;
            kurz(&format!("EIN WEG {n} | {m} | Mittel {mittel:.0} W, Grenze am Ende {:?}", e.cap.last()), &e);
            assert!(e.lang <= 35 && e.starts[0] == 0, "{n} {m}: {} s, {:?}", e.lang, e.starts);
            if n != "nur direkt" {
                // Ruhige Werte: höchstens eine Stufe hoch alle 5 min.
                let hoch = e.verlauf[40..].windows(2).filter(|v| v[1][0] > v[0][0]).count();
                assert!(hoch <= 7, "{n} {m}: {hoch} Stufen nach oben");
                assert!(mittel >= if m == "PV 6,5 kW fest" { 9000.0 } else { 4140.0 }, "{n} {m}: {mittel}");
            }
        }
    }
}

/// Von Hand (ems/direct) neben einem Ladepunkt an evcc: 4,2 dann 14 kW; Hinweis sichtbar?
#[tokio::test]
async fn von_hand() {
    for control in ["ems", "direct"] {
        for antw in [None, Some(true), Some(false)] {
            let mut p = json!({"devices": [{"id": "g", "name": "Garage", "kind": "ladepunkt", "powerW": 11000, "control": control}]});
            if let Some(a) = antw {
                p["wallboxPairs"] = json!([{"pair": "g|evcc:1|Box 1", "same": a}]);
            }
            let r = r3(&format!("k4{control}{antw:?}"), p, json!({"type": "evcc"}));
            let e = welt3(&r, &[b(true, 1, vec![IMMER])], &S { limit: vec![(20, Some(4200.0)), (200, Some(14000.0))], ..std_s() });
            let s = r.rt.summary(&r.ctx);
            kurz(
                &format!(
                    "VON HAND {control} Antwort {antw:?} vor/nach Lockerung {:.0}/{:.0} W, Hinweise {:?}, pairs {} ",
                    e.verlauf[190][0],
                    e.verlauf[400][0],
                    codes(&s),
                    s["pairs"]
                ),
                &e,
            );
            // Mit Direktsteuerung ändert die Antwort keine Grenze: nach der Lockerung wieder voll.
            if control == "direct" || antw == Some(true) {
                assert!(e.verlauf[400][0] >= 10_350.0, "{control} {antw:?}: {:?}", e.verlauf[400]);
            }
        }
    }
}

/// Bekannte Boxen, alle wollen dauernd laden: Pendeln und Überschreitung nach Ursache getrennt.
#[tokio::test]
async fn bekannte_boxen() {
    for (n, wb, bx, antw) in [
        ("D+E1 andere", goe(), vec![b(true, 0, vec![IMMER]), b(false, 1, vec![IMMER])], vec![(1, 1, Some(false))]),
        ("zwei an evcc", json!({"type": "evcc"}), vec![b(true, 1, vec![IMMER]), b(false, 2, vec![IMMER])], vec![]),
        ("eine an evcc", json!({"type": "evcc"}), vec![b(true, 1, vec![IMMER])], vec![]),
    ] {
        for (m, pv) in [
            ("ohne PV", vec![]),
            ("PV fest 8 kW", vec![(0, 8000.0)]),
            ("PV 8 kW bis 200", vec![(0, 8000.0), (200, 0.0)]),
            ("PV 0/8 kW je 5 min", (0..20).map(|j| (j * 60, if j % 2 == 0 { 0.0 } else { 8000.0 })).collect()),
            ("PV 4/8 kW je 1 min", (0..60).map(|j| (j * 12, if j % 2 == 0 { 4000.0 } else { 8000.0 })).collect::<Vec<_>>()),
        ] {
            for pvr in [true, false] {
                let (mut st, mut lang, mut sum, mut mittel, mut zahl) = (vec![], 0, 0, 0.0, 0.0);
                for l in [4200.0, 5000.0, 7560.0, 9000.0, 14000.0] {
                    for (sz, ec, em) in [(1, 0, 3), (2, 3, 3), (6, 3, 6)] {
                        if !pvr && !pv.is_empty() && m != "PV 0/8 kW je 5 min" {
                            continue;
                        }
                        let r = r3(&format!("m1{n}{m}{pvr}{l}{sz}"), json!({"usePvSurplus": pvr}), wb.clone());
                        let e =
                            welt3(&r, &bx, &S { limit: vec![(20, Some(l))], pv: pv.clone(), sz, ec, em, antw: antw.clone(), ..std_s() });
                        assert!(
                            e.lang <= 5 * (sz + ec + 2).max(7) as i64,
                            "{n} {m} {pvr} {l} {sz}/{ec}/{em}: {} s, +{:.0} W",
                            e.lang,
                            e.max_ueber
                        );
                        assert!(
                            e.max_starts_je_dimmung <= if bx.len() == 1 { 0 } else { 3 },
                            "{n} {m} {l} {sz}/{ec}/{em}: {:?} Starts in 40 min",
                            e.starts
                        );
                        st.push(e.max_starts_je_dimmung);
                        lang = lang.max(e.lang);
                        sum += e.summe;
                        mittel += e.verlauf[60..].iter().map(|v| v.iter().sum::<f64>()).sum::<f64>() / (e.verlauf.len() - 60) as f64;
                        zahl += 1.0;
                    }
                }
                if zahl > 0.0 {
                    println!(
                        "M1 {n} | {m} | PV-Rechnung {pvr} | meiste Starts einer Box je Dimmung {:?} | drüber längstens {lang} s, Summe {sum} s in {zahl} Läufen | Mittel {:.0} W",
                        st,
                        mittel / zahl
                    );
                }
            }
        }
    }
}

/// Die Vorgabe wechselt alle 2 min zwischen 4,2 und 14 kW: Ein offenes Paar wird nicht jedes Mal neu entschieden.
#[tokio::test]
async fn schnell_wechselnde_vorgabe_pendelt_nicht() {
    let limit: Vec<_> = (0..40).map(|j| (20 + j * 24, Some(if j % 2 == 0 { 4200.0 } else { 14000.0 }))).collect();
    for (n, bx) in [("eine", vec![b(true, 1, vec![IMMER])]), ("zwei", vec![b(true, 0, vec![IMMER]), b(false, 1, vec![IMMER])])] {
        let r = r3(&format!("wechsel-{n}"), json!({}), goe());
        let e = welt3(&r, &bx, &S { limit: limit.clone(), takte: 740, ..std_s() });
        kurz(&format!("WECHSEL {n}"), &e);
        assert!(e.lang <= 35 && e.starts.iter().all(|s| *s <= 3), "{n}: {} s, {:?} Starts in 60 min", e.lang, e.starts);
    }
}
