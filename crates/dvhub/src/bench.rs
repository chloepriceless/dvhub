//! `dvhub poll-bench`: Poll-Betrieb wie Node (Leseplan aus der echten config.json + Herstellerprofil,
//! Takt `meterPollMs`, Backoff) gegen ein Gerät oder `dvhub-sim`. Schreibt Telemetrie-Proben in einen
//! Ringpuffer (optional stapelweise alle 5 s in eine NDJSON-Datei, wie der Store-Schreiber) und gibt
//! je Intervall eine Messzeile aus: RSS, Spitze, CPU-Anteil, Takt-Latenz p50/p95/max, Fehler.

use crate::procstat;
use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::Poller;
use dvhub_drivers::telemetry::{Ring, Sample};
use dvhub_io::modbus::{ClientOptions, ModbusClient};
use dvhub_types::SystemClock;
use serde_json::{Value, json};
use std::io::Write;
use std::time::{Duration, Instant};

struct Opts {
    config: String,
    target: Option<(String, u16)>,
    seconds: u64,
    poll_ms: Option<u64>,
    every: u64,
    ring: usize,
    samples_out: Option<String>,
    idle_s: u64,
    /// Stress: feste Pause statt meterPollMs (umgeht Nodes Mindesttakt 1000 ms).
    raw_interval_ms: Option<u64>,
    /// Schatten-Vergleich: voller Lesestand (Zähler, alle Victron-Punkte, Netzspannung, dvRegs) als NDJSON.
    full_out: Option<String>,
    /// Mindestabstand zwischen zwei Zeilen in `full_out` (0 = jeder Durchlauf).
    full_every_ms: u64,
}

fn parse(rest: &[String]) -> Option<Opts> {
    let mut o = Opts {
        config: String::new(),
        target: None,
        seconds: 60,
        poll_ms: None,
        every: 10,
        ring: 1800,
        samples_out: None,
        idle_s: 0,
        raw_interval_ms: None,
        full_out: None,
        full_every_ms: 0,
    };
    let mut it = rest.iter();
    while let Some(k) = it.next() {
        let mut v = || it.next().cloned();
        match k.as_str() {
            "--config" => o.config = v()?,
            "--target" => {
                let t = v()?;
                let (h, p) = t.rsplit_once(':')?;
                o.target = Some((h.to_string(), p.parse().ok()?));
            }
            "--seconds" => o.seconds = v()?.parse().ok()?,
            "--poll-ms" => o.poll_ms = Some(v()?.parse().ok()?),
            "--stats-every-s" => o.every = v()?.parse().ok()?,
            "--ring" => o.ring = v()?.parse().ok()?,
            "--samples-out" => o.samples_out = Some(v()?),
            "--idle-s" => o.idle_s = v()?.parse().ok()?,
            "--raw-interval-ms" => o.raw_interval_ms = Some(v()?.parse().ok()?),
            "--full-out" => o.full_out = Some(v()?),
            "--full-every-ms" => o.full_every_ms = v()?.parse().ok()?,
            _ => return None,
        }
    }
    (!o.config.is_empty()).then_some(o)
}

/// Host/Port in allen Verbindungsfeldern ersetzen (victron, meter, points, controlWrite, dvControl).
fn retarget(v: &mut Value, host: &str, port: u16) {
    let set = |e: &mut Value| {
        if let Some(o) = e.as_object_mut() {
            o.insert("host".into(), json!(host));
            o.insert("port".into(), json!(port));
        }
    };
    if let Some(x) = v.get_mut("victron") {
        set(x);
    }
    if let Some(x) = v.get_mut("meter") {
        set(x);
    }
    // Zweiter Sungrow-WR (V-REST1): sonst liest der eigene Leser weiter das echte Gerät. Nur wenn er konfiguriert ist
    // (Host gesetzt), damit ein abgeschalteter zweiter WR abgeschaltet bleibt.
    if let Some(x) = v.get_mut("sungrow").and_then(|s| s.get_mut("secondInverter"))
        && x.get("host").and_then(Value::as_str).is_some_and(|h| !h.trim().is_empty())
    {
        set(x);
    }
    for b in ["points", "controlWrite", "dvControl"] {
        if let Some(o) = v.get_mut(b).and_then(Value::as_object_mut) {
            for (k, e) in o.iter_mut() {
                if e.is_object() && k != "negativePriceProtection" {
                    set(e);
                }
            }
        }
    }
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

pub fn run(rest: &[String]) -> i32 {
    let Some(o) = parse(rest) else {
        eprintln!("poll-bench: --config fehlt oder Argument ungültig");
        return 2;
    };
    let workers = std::thread::available_parallelism().map(|n| n.get().min(2)).unwrap_or(1);
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("poll-bench: Laufzeit: {e}");
            return 1;
        }
    };
    rt.block_on(async move { bench(o, workers).await })
}

async fn bench(o: Opts, workers: usize) -> i32 {
    let t_start = Instant::now();
    let base = procstat::sample();
    let loaded = match dvhub_config::load_config_file(&o.config) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("poll-bench: config: {e}");
            return 1;
        }
    };
    if !loaded.valid {
        eprintln!("poll-bench: config ungültig ({:?})", loaded.parse_error_kind);
        return 1;
    }
    let mut eff = loaded.effective_config.clone();
    if let Some((h, p)) = &o.target {
        retarget(&mut eff, h, *p);
    }
    if let Some(ms) = o.poll_ms {
        eff["meterPollMs"] = json!(ms);
    }
    let cfg = EffectiveConfig::new(eff);
    let plan = match build_plan(&cfg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("poll-bench: {e}");
            return 1;
        }
    };
    let per_cycle = plan.requests_per_cycle();
    let poll_ms = plan.poll_ms;
    // E7: Anfrage-Taktung des Herstellerprofils für die Anlagen-Verbindung.
    let pacing = plan.pacing.clone().into_iter().collect();
    // E12: RTU über TCP (transparentes RS485-Gateway) für die Anlagen-Verbindung.
    let rtu = plan.rtu.clone().into_iter().collect();
    let reader = ModbusClient::read_only(ClientOptions { read_only: true, pacing, rtu, ..Default::default() });
    let mut poller = Poller::new(plan, reader, SystemClock);
    spawn_sungrow_second(&poller);
    let mut ring = Ring::new(o.ring);
    let Some((mut out_file, mut full_file)) = open_out_files(&o) else { return 1 };
    let mut next_full_ms = 0i64;
    let meter_raw = poller.plan.meter.as_ref().and_then(meter_raw_format);
    let loaded_s = procstat::sample();
    println!(
        "{}",
        json!({"event":"start","requests_per_cycle":per_cycle,"poll_ms":poll_ms,"rss_kb_start":base.rss_kb,"rss_kb_after_config":loaded_s.rss_kb,"anon_kb_start":base.anon_kb,"anon_kb_after_config":loaded_s.anon_kb,"threads":loaded_s.threads,"workers":workers,"startup_ms":t_start.elapsed().as_millis() as u64})
    );
    // Leerlauf-Messung: Laufzeit steht, Config geladen, noch kein Poll.
    if o.idle_s > 0 {
        tokio::time::sleep(Duration::from_secs(o.idle_s)).await;
        let s = procstat::sample();
        println!(
            "{}",
            json!({"event":"idle","after_s":o.idle_s,"rss_kb":s.rss_kb,"hwm_kb":s.hwm_kb,"cpu_ms":s.cpu_ms,"threads":s.threads})
        );
    }
    let deadline = Instant::now() + Duration::from_secs(o.seconds);
    let mut next_stats = Instant::now() + Duration::from_secs(o.every);
    let mut lat: Vec<u64> = Vec::new();
    let (mut cycles, mut req, mut errs, mut cycles_total) = (0u64, 0u64, 0u64, 0u64);
    let mut last_cpu = procstat::sample();
    let mut last_t = Instant::now();
    let mut flushed_total = 0u64;
    let mut next_flush = Instant::now() + Duration::from_secs(5);
    let mut max_rss = 0u64;
    let mut max_anon = 0u64;
    let mut errors_total = 0u64;
    let mut sum_lat_all: Vec<u64> = Vec::new();
    while Instant::now() < deadline {
        let rep = poller.poll_once().await;
        cycles += 1;
        cycles_total += 1;
        req += u64::from(rep.requests);
        errs += u64::from(rep.errors);
        errors_total += u64::from(rep.errors);
        lat.push(rep.duration_us);
        if let Err(e) = push_sample(&mut ring, &mut out_file, &mut flushed_total, Sample::from_state(&poller.meter, &poller.victron, &rep))
        {
            eprintln!("poll-bench: Proben schreiben: {e}");
            return 1;
        }
        if let Some(f) = full_file.as_mut() {
            let now_ms = dvhub_config::load::now_ms();
            if now_ms >= next_full_ms {
                next_full_ms = now_ms + o.full_every_ms as i64;
                let line = json!({"ts_ms":now_ms,"cycle":rep,"meter":poller.meter,"meter_raw":meter_raw,"victron":poller.victron,"dv_regs":poller.dv_regs});
                if let Err(e) = writeln!(f, "{line}").and_then(|()| f.flush()) {
                    eprintln!("poll-bench: --full-out schreiben: {e}");
                    return 1;
                }
            }
        }
        if Instant::now() >= next_flush {
            next_flush += Duration::from_secs(5);
            if let Err(e) = flush(&mut out_file, &ring, &mut flushed_total) {
                eprintln!("poll-bench: Proben schreiben: {e}");
                return 1;
            }
        }
        if Instant::now() >= next_stats {
            next_stats += Duration::from_secs(o.every);
            let s = procstat::sample();
            let dt = last_t.elapsed().as_secs_f64();
            let cpu_pct = (s.cpu_ms.saturating_sub(last_cpu.cpu_ms)) as f64 / (dt * 1000.0) * 100.0;
            lat.sort_unstable();
            max_rss = max_rss.max(s.rss_kb);
            max_anon = max_anon.max(s.anon_kb);
            println!(
                "{}",
                json!({"event":"stats","t_s":t_start.elapsed().as_secs(),"cycles":cycles,"requests":req,"errors":errs,
                       "cycle_us_p50":pct(&lat,0.5),"cycle_us_p95":pct(&lat,0.95),"cycle_us_max":lat.last().copied().unwrap_or(0),
                       "rss_kb":s.rss_kb,"hwm_kb":s.hwm_kb,"cpu_pct":(cpu_pct*100.0).round()/100.0,"threads":s.threads,
                       "ring":ring.len(),"meter_ok":poller.meter.ok,"soc":poller.victron.values.get("soc").copied().flatten()})
            );
            sum_lat_all.extend_from_slice(&lat);
            lat.clear();
            cycles = 0;
            req = 0;
            errs = 0;
            last_cpu = s;
            last_t = Instant::now();
        }
        let delay = o.raw_interval_ms.unwrap_or_else(|| poller.next_delay_ms());
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    // Rest der Proben nach dem letzten 5-s-Stapel.
    if let Err(e) = flush(&mut out_file, &ring, &mut flushed_total) {
        eprintln!("poll-bench: Proben schreiben: {e}");
        return 1;
    }
    print_end(t_start, &mut sum_lat_all, &lat, cycles_total, max_rss, max_anon, errors_total, poller.meter.ok);
    0
}

/// Abschlusszeile (`end`) mit Perzentilen über alle Takte, Speicher- und CPU-Kennzahlen.
#[allow(clippy::too_many_arguments)]
fn print_end(
    t_start: Instant,
    sum_lat_all: &mut Vec<u64>,
    lat: &[u64],
    cycles_total: u64,
    max_rss: u64,
    max_anon: u64,
    errors_total: u64,
    meter_ok: bool,
) {
    sum_lat_all.extend_from_slice(lat);
    sum_lat_all.sort_unstable();
    let s = procstat::sample();
    let total_s = t_start.elapsed().as_secs_f64();
    println!(
        "{}",
        json!({"event":"end","seconds":total_s.round(),"cycles":cycles_total,"cycle_us_p50":pct(sum_lat_all,0.5),"cycle_us_p95":pct(sum_lat_all,0.95),
               "cycle_us_p99":pct(sum_lat_all,0.99),"cycle_us_max":sum_lat_all.last().copied().unwrap_or(0),
               "rss_kb":s.rss_kb,"hwm_kb":s.hwm_kb,"max_rss_kb_seen":max_rss.max(s.rss_kb),"anon_kb":s.anon_kb,"max_anon_kb_seen":max_anon.max(s.anon_kb),"cpu_ms_total":s.cpu_ms,
               "cpu_pct_avg":((s.cpu_ms as f64)/(total_s*1000.0)*10000.0).round()/100.0,
               "blocked_writes":dvhub_io::guard::blocked_write_count(),"errors_total":errors_total,"meter_ok":meter_ok})
    );
}

/// Zweiter Sungrow-WR (Master/Slave): nur lesend, eigener Modbus-Client, eigener 5-s-Takt (sungrow-second.js).
fn spawn_sungrow_second(poller: &Poller<dvhub_io::modbus::ModbusReader, SystemClock>) {
    if dvhub_drivers::sungrow::resolve_second_inverter(&poller.plan.sungrow_cfg).enabled {
        let handle = poller.sungrow_second_handle();
        let cfg = poller.plan.sungrow_cfg.clone();
        let reader2 = ModbusClient::read_only(ClientOptions { read_only: true, ..Default::default() });
        tokio::spawn(async move {
            let mut second = dvhub_drivers::sungrow::SungrowSecond::new();
            let mut iv = tokio::time::interval(Duration::from_millis(dvhub_drivers::sungrow::SUNGROW_SECOND_TICK_MS));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                iv.tick().await;
                second.tick(&cfg, &reader2, || dvhub_types::Clock::now_ms(&SystemClock)).await;
                if let Ok(mut h) = handle.lock() {
                    *h = second.state.clone();
                }
            }
        });
    }
}

/// Öffnet die angeforderten Ausgabedateien (Proben, Vollbild); `None` nach der Fehlermeldung, wenn eine nicht geht.
fn open_out_files(o: &Opts) -> Option<(Option<std::fs::File>, Option<std::io::BufWriter<std::fs::File>>)> {
    // Angeforderte Probenausgabe muss funktionieren – sonst Abbruch statt stiller Verlust.
    let out_file = match &o.samples_out {
        None => None,
        Some(p) => match std::fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("poll-bench: --samples-out {p}: {e}");
                return None;
            }
        },
    };
    let full_file = match &o.full_out {
        None => None,
        Some(p) => match std::fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(f) => Some(std::io::BufWriter::new(f)),
            Err(e) => {
                eprintln!("poll-bench: --full-out {p}: {e}");
                return None;
            }
        },
    };
    Some((out_file, full_file))
}

/// Form von `meter.raw` für den Schatten-Vergleich, gleiche Regel wie
/// `Poller::poll_meter`: `float32` = dekodierte Watt `[gesamt, L1, L2, L3]`, sonst Registerwörter
/// (`u16`, Vorzeichen per s16). SPiNE-HTTP legt wie float32 dekodierte Watt `[gesamt, L1, L2, L3]` ab.
/// Zähler `layout: point` legt wie float32 dekodierte Watt `[gesamt, L1, L2, L3]` ab (`dvhub-read`).
fn meter_raw_format(m: &dvhub_config::profile::MeterConf) -> Option<&'static str> {
    let layout_point = m.extra.get("layout").and_then(serde_json::Value::as_str).is_some_and(|l| l.eq_ignore_ascii_case("point"));
    match m.read_type.as_deref().unwrap_or("").to_ascii_lowercase().as_str() {
        "spine-http" => Some("float32"),
        _ if layout_point => Some("float32"),
        "float32" => Some("float32"),
        _ => Some("u16"),
    }
}

/// Probe in den Ring legen. Würde der Ring dabei eine noch nicht ausgegebene Probe verwerfen (kleiner `--ring`),
/// wird vorher weggeschrieben (V-REST1).
fn push_sample(ring: &mut Ring, out: &mut Option<std::fs::File>, flushed_total: &mut u64, s: Sample) -> std::io::Result<()> {
    if ring.len() == ring.capacity() && ring.total.saturating_sub(*flushed_total) >= ring.capacity() as u64 {
        flush(out, ring, flushed_total)?;
    }
    ring.push(s);
    Ok(())
}

/// Neue Proben seit dem letzten Stapel anhängen; Fehler gehen an den Aufrufer.
fn flush(out: &mut Option<std::fs::File>, ring: &Ring, flushed_total: &mut u64) -> std::io::Result<()> {
    let Some(f) = out.as_mut() else { return Ok(()) };
    for s in ring.drain_since(*flushed_total) {
        writeln!(f, "{}", serde_json::to_string(&s).unwrap_or_default())?;
    }
    f.flush()?;
    *flushed_total = ring.total;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{meter_raw_format, push_sample, retarget};
    use dvhub_config::profile::MeterConf;
    use dvhub_drivers::telemetry::{Ring, Sample};
    use std::io::Read;

    #[test]
    fn retarget_leitet_auch_den_zweiten_sungrow_um() {
        let mut v = serde_json::json!({"sungrow": {"secondInverter": {"host": "192.168.1.99", "port": 502}}});
        retarget(&mut v, "127.0.0.1", 1502);
        assert_eq!(v["sungrow"]["secondInverter"]["host"], "127.0.0.1");
        assert_eq!(v["sungrow"]["secondInverter"]["port"], 1502);
        // Ohne Host bleibt der zweite WR aus.
        let mut v = serde_json::json!({"sungrow": {"secondInverter": {"host": ""}}});
        retarget(&mut v, "127.0.0.1", 1502);
        assert_eq!(v["sungrow"]["secondInverter"]["host"], "");
    }

    #[test]
    fn kleiner_ring_verliert_keine_probe() {
        let path = std::env::temp_dir().join(format!("dvhub-bench-ring-{}.jsonl", std::process::id()));
        let mut out = Some(std::fs::File::create(&path).unwrap());
        let (mut ring, mut flushed) = (Ring::new(1), 0u64);
        for _ in 0..5 {
            push_sample(
                &mut ring,
                &mut out,
                &mut flushed,
                Sample::from_state(&Default::default(), &Default::default(), &Default::default()),
            )
            .unwrap();
        }
        super::flush(&mut out, &ring, &mut flushed).unwrap();
        let mut text = String::new();
        std::fs::File::open(&path).unwrap().read_to_string(&mut text).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(text.lines().count(), 5);
        assert_eq!(flushed, 5);
    }

    fn m(rt: Option<&str>) -> MeterConf {
        MeterConf { read_type: rt.map(Into::into), ..Default::default() }
    }

    #[test]
    fn meter_raw_wie_poll_meter() {
        assert_eq!(meter_raw_format(&m(Some("float32"))), Some("float32"));
        assert_eq!(meter_raw_format(&m(Some("Float32"))), Some("float32"));
        assert_eq!(meter_raw_format(&m(None)), Some("u16"));
        assert_eq!(meter_raw_format(&m(Some("int16"))), Some("u16"));
        assert_eq!(meter_raw_format(&m(Some("spine-http"))), Some("float32"));
        // layout point: dekodierte Watt, auch bei int32/uint32 (`dvhub-read`)
        let mut p = m(Some("int32"));
        p.extra.insert("layout".into(), serde_json::json!("Point"));
        assert_eq!(meter_raw_format(&p), Some("float32"));
        assert_eq!(meter_raw_format(&m(Some("int32"))), Some("u16"));
    }
}
